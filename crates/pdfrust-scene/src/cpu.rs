//! Small CPU rasterizer for display lists (vello_cpu), used where the GPU
//! path cannot express something directly — currently tiling patterns whose
//! cells are too small/numerous to replay as vector copies. The cell is
//! rasterized once per region and painted as a repeating image, the way
//! hayro's renderer does (`hayro/src/tiling.rs`). Shadings and patterns
//! inside such a cell are drawn too: a shading is sampled at the raster's
//! resolution, a nested pattern rasterized the same way (a few levels deep).

use std::sync::Arc;

use hayro_interpret::pattern::ShadingPattern;
use pdfrust_core::kurbo::{Affine, BezPath, Rect, Shape as _, Vec2};
use pdfrust_core::peniko::{BlendMode, Extend, Fill, ImageQuality, ImageSampler};
use vello_cpu::{Image, ImageSource, Mask, PixelMetadata, Pixmap, RenderContext, Resources};

use crate::encode::convert_blend;
use crate::list::{Brush, DisplayList, Item, MaskKind, Shape, TilingCell, intersect, is_empty, overlaps};
use crate::record::warn_once;

/// Nesting of masks and patterns followed in one CPU raster.
const MAX_DEPTH: u32 = 8;
/// Largest edge of a rasterized pattern period, in pixels: a larger period
/// is rasterized at this size and scaled up.
pub(crate) const MAX_PERIOD_EDGE: f64 = 2048.0;
/// Cell copies drawn into one rasterized period at most (a cell much larger
/// than its step overlaps the period many times).
pub(crate) const MAX_PERIOD_COPIES: f64 = 1024.0;

/// Rasterize `copies` (each a transform from list space to pixels) of `list`
/// into a `w x h` premultiplied RGBA8 buffer.
pub(crate) fn rasterize(list: &DisplayList, w: u16, h: u16, copies: &[Affine]) -> Vec<u8> {
    rasterize_at(list, w, h, copies, 0)
}

fn rasterize_at(list: &DisplayList, w: u16, h: u16, copies: &[Affine], depth: u32) -> Vec<u8> {
    let mut ctx = RenderContext::new(w, h);
    let target = Rect::new(0.0, 0.0, w as f64, h as f64);
    for t in copies {
        let region = t.inverse().transform_rect_bbox(target);
        draw_list(&mut ctx, list, region, *t, w, h, depth);
    }
    ctx.flush();
    let mut pix = Pixmap::new(w, h);
    ctx.render(&mut pix, &mut Resources::default());
    pix.data_as_u8_slice().to_vec()
}

/// How one period of a tiling pattern is rasterized.
pub(crate) struct Period {
    /// Raster size in pixels.
    pub(crate) w: u32,
    pub(crate) h: u32,
    /// Pattern space → raster pixels (the period `[0, xs) x [0, ys)` onto
    /// the raster).
    pub(crate) s: Affine,
    /// The cell copies overlapping the period, pattern space → raster pixels.
    pub(crate) copies: Vec<Affine>,
}

fn invertible(t: &Affine) -> bool {
    let d = t.determinant();
    d.is_finite() && d.abs() > 1e-12
}

/// The raster of one period of `cell` drawn through `m` (pattern space →
/// device pixels), at device resolution up to [`MAX_PERIOD_EDGE`]. `None`
/// for a degenerate pattern or one whose period more than
/// [`MAX_PERIOD_COPIES`] cell copies overlap.
pub(crate) fn period_layout(cell: &TilingCell, m: Affine) -> Option<Period> {
    let c = m.as_coeffs();
    let ax = Vec2::new(c[0], c[1]).hypot();
    let ay = Vec2::new(c[2], c[3]).hypot();
    let (xs, ys) = (cell.x_step.abs(), cell.y_step.abs());
    if !(xs > 0.0 && ys > 0.0 && xs.is_finite() && ys.is_finite()) || !invertible(&m) {
        return None;
    }
    let w = (xs * ax).round().clamp(1.0, MAX_PERIOD_EDGE);
    let h = (ys * ay).round().clamp(1.0, MAX_PERIOD_EDGE);
    if !(w.is_finite() && h.is_finite()) {
        return None;
    }
    let s = Affine::scale_non_uniform(w / xs, h / ys);
    let cb = intersect(cell.list.bbox, cell.bbox);
    if is_empty(&cb) {
        return None;
    }
    // Copies of the cell overlapping the period [0, xs) x [0, ys).
    let i0 = ((0.0 - cb.x1) / xs).floor();
    let i1 = ((xs - cb.x0) / xs).ceil();
    let j0 = ((0.0 - cb.y1) / ys).floor();
    let j1 = ((ys - cb.y0) / ys).ceil();
    let n = (i1 - i0 + 1.0) * (j1 - j0 + 1.0);
    if !(n.is_finite() && n <= MAX_PERIOD_COPIES) {
        return None;
    }
    let mut copies = Vec::with_capacity(n as usize);
    for j in j0 as i64..=j1 as i64 {
        for i in i0 as i64..=i1 as i64 {
            copies.push(s * Affine::translate((i as f64 * xs, j as f64 * ys)));
        }
    }
    Some(Period { w: w as u32, h: h as u32, s, copies })
}

fn shape_path(s: &Shape, list: &DisplayList) -> BezPath {
    match s {
        Shape::Rect(r) => r.to_path(0.1),
        Shape::Path(p) => list.paths.get(p).to_bez(),
    }
}

fn set_fill_rule(ctx: &mut RenderContext, rule: Fill) {
    ctx.set_fill_rule(rule);
}

/// `shading` sampled at pixel resolution over the part of the `w x h`
/// raster that the list-space box `bbox` covers (`t`: list space →
/// pixels): the texture and its transform to pixels.
fn shading_image(pattern: &ShadingPattern, t: Affine, bbox: Rect, w: u16, h: u16) -> Option<(Pixmap, Affine)> {
    let dev = intersect(t.transform_rect_bbox(bbox), Rect::new(0.0, 0.0, w as f64, h as f64));
    if is_empty(&dev) {
        return None;
    }
    let dev = Rect::new(dev.x0.floor(), dev.y0.floor(), dev.x1.ceil(), dev.y1.ceil());
    if dev.width() < 1.0 || dev.height() < 1.0 {
        return None;
    }
    // Sampled with the grid at the origin (mesh shadings are sampled at
    // integer positions, see `Encoder::paint_shading`).
    let off = Affine::translate((-dev.x0, -dev.y0));
    let mut p = pattern.clone();
    p.matrix = off * t * p.matrix;
    let encoded = p.encode();
    let local = Rect::new(0.0, 0.0, dev.width(), dev.height());
    let mut data = Vec::with_capacity(local.width() as usize * local.height() as usize * 4);
    let (tw, th, grid) = encoded.sample_texture(local, 1.0, |c| {
        let a = c[3].clamp(0.0, 1.0);
        data.extend_from_slice(&[
            (c[0].clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8,
            (c[1].clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8,
            (c[2].clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8,
            (a * 255.0 + 0.5) as u8,
        ]);
    });
    if tw > u16::MAX as u32 || th > u16::MAX as u32 || data.len() != tw as usize * th as usize * 4 {
        return None;
    }
    let pix = Pixmap::from_parts(
        data,
        tw as u16,
        th as u16,
        PixelMetadata { may_have_transparency: true, alpha_type: pdfrust_core::peniko::ImageAlphaType::AlphaPremultiplied },
    );
    Some((pix, off.inverse() * grid))
}

/// Paint what `draw` draws with `brush`: `t` maps list space to pixels, `m`
/// the item's space to list space, `bbox` is the item's list-space box.
/// `draw` runs with the transform `t * m` set; nothing is drawn when the
/// brush cannot be set up.
#[allow(clippy::too_many_arguments)]
fn with_brush(
    ctx: &mut RenderContext,
    brush: &Brush,
    t: Affine,
    m: Affine,
    bbox: Rect,
    (w, h): (u16, u16),
    depth: u32,
    draw: impl FnOnce(&mut RenderContext),
) {
    let tm = t * m;
    let mut opacity = None;
    let clip: Option<&BezPath> = match brush {
        Brush::Solid(c) => {
            ctx.set_paint(*c);
            ctx.set_paint_transform(Affine::IDENTITY);
            None
        }
        Brush::Gradient(g) => {
            if !invertible(&m) {
                return;
            }
            ctx.set_paint(g.gradient.clone());
            ctx.set_paint_transform(m.inverse() * g.transform);
            g.clip.as_deref()
        }
        Brush::Shading { pattern, clip } => {
            if !invertible(&tm) {
                return;
            }
            let Some((pix, to_px)) = shading_image(pattern, t, bbox, w, h) else { return };
            ctx.set_paint(Image {
                image: ImageSource::Pixmap(Arc::new(pix)),
                sampler: ImageSampler {
                    x_extend: Extend::Pad,
                    y_extend: Extend::Pad,
                    quality: ImageQuality::Medium,
                    alpha: 1.0,
                },
            });
            ctx.set_paint_transform(tm.inverse() * to_px);
            clip.as_deref()
        }
        Brush::Tiling(cell) => {
            if depth >= MAX_DEPTH || !invertible(&tm) {
                return;
            }
            let pm = t * cell.matrix;
            let Some(period) = period_layout(cell, pm) else {
                warn_once!("a pattern inside a CPU-rasterized pattern cell is too dense to draw; left out");
                return;
            };
            let data = rasterize_at(&cell.list, period.w as u16, period.h as u16, &period.copies, depth + 1);
            let pix = Pixmap::from_parts(
                data,
                period.w as u16,
                period.h as u16,
                PixelMetadata { may_have_transparency: true, alpha_type: pdfrust_core::peniko::ImageAlphaType::AlphaPremultiplied },
            );
            ctx.set_paint(Image {
                image: ImageSource::Pixmap(Arc::new(pix)),
                sampler: ImageSampler {
                    x_extend: Extend::Repeat,
                    y_extend: Extend::Repeat,
                    quality: ImageQuality::Medium,
                    alpha: 1.0,
                },
            });
            ctx.set_paint_transform(tm.inverse() * pm * period.s.inverse());
            (cell.opacity < 1.0).then(|| opacity = Some(cell.opacity));
            None
        }
    };
    if let Some(c) = clip {
        ctx.set_transform(t);
        ctx.push_clip_layer(c);
    }
    if opacity.is_some() {
        ctx.push_layer(None, None, opacity, None, None);
    }
    ctx.set_transform(tm);
    draw(ctx);
    if opacity.is_some() {
        ctx.pop_layer();
    }
    if clip.is_some() {
        ctx.pop_layer();
    }
}

fn draw_list(ctx: &mut RenderContext, list: &DisplayList, region: Rect, t: Affine, w: u16, h: u16, depth: u32) {
    if depth > MAX_DEPTH || !overlaps(&list.bbox, &region) {
        return;
    }
    let e = &list.entries;
    let mut open: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < e.len() {
        let en = &e[i];
        match &en.item {
            Item::PushClip { shape, rule, end } => {
                if !overlaps(&en.bbox, &region) {
                    i = *end + 1;
                    continue;
                }
                ctx.set_transform(t);
                set_fill_rule(ctx, *rule);
                ctx.push_clip_layer(&shape_path(shape, list));
                open.push(i);
            }
            Item::PushGroup { opacity, blend, mask, end } => {
                if !overlaps(&en.bbox, &region) {
                    i = *end + 1;
                    continue;
                }
                let m = mask.as_ref().map(|m| {
                    let mut sub = RenderContext::new(w, h);
                    let full = Rect::new(0.0, 0.0, w as f64, h as f64);
                    if m.invert {
                        // 1 - luminosity, as in `Encoder::encode_mask`.
                        sub.set_transform(Affine::IDENTITY);
                        sub.set_paint(pdfrust_core::peniko::Color::WHITE);
                        sub.fill_rect(&full);
                        sub.push_blend_layer(BlendMode::new(
                            pdfrust_core::peniko::Mix::Difference,
                            pdfrust_core::peniko::Compose::SrcOver,
                        ));
                        sub.set_paint(m.background.unwrap_or(pdfrust_core::peniko::Color::BLACK));
                        sub.fill_rect(&full);
                    } else if let Some(bg) = m.background {
                        sub.set_transform(Affine::IDENTITY);
                        sub.set_paint(bg);
                        sub.fill_rect(&full);
                    }
                    draw_list(&mut sub, &m.list, intersect(region, en.bbox), t, w, h, depth + 1);
                    if m.invert {
                        sub.pop_layer();
                    }
                    sub.flush();
                    let mut pix = Pixmap::new(w, h);
                    sub.render(&mut pix, &mut Resources::default());
                    match m.kind {
                        MaskKind::Luminosity => Mask::new_luminance(&pix),
                        MaskKind::Alpha => Mask::new_alpha(&pix),
                    }
                });
                ctx.set_transform(t);
                let b: BlendMode = convert_blend(*blend);
                ctx.push_layer(None, Some(b), Some(*opacity), m, None);
                open.push(i);
            }
            Item::Pop => {
                if open.pop().is_some() {
                    ctx.pop_layer();
                }
            }
            Item::Fill { shape, transform, rule, brush } => {
                if overlaps(&en.bbox, &region) {
                    set_fill_rule(ctx, *rule);
                    with_brush(ctx, brush, t, *transform, en.bbox, (w, h), depth, |ctx| match shape {
                        Shape::Rect(r) => ctx.fill_rect(r),
                        Shape::Path(p) => ctx.fill_path(&list.paths.get(p).to_bez()),
                    });
                }
            }
            Item::Stroke { shape, transform, style, brush, .. } => {
                if overlaps(&en.bbox, &region) {
                    // Inside pattern cells hayro does not enforce a minimum width.
                    let mut s = list.strokes[*style as usize].clone();
                    let f = max_factor(&(t * *transform));
                    if f > 0.0 {
                        s.width = s.width.max(0.01 / f);
                    }
                    ctx.set_stroke(s);
                    with_brush(ctx, brush, t, *transform, en.bbox, (w, h), depth, |ctx| {
                        ctx.stroke_path(&shape_path(shape, list))
                    });
                }
            }
            Item::Glyphs { glyphs, brush } => {
                if overlaps(&en.bbox, &region) {
                    set_fill_rule(ctx, Fill::NonZero);
                    for g in glyphs {
                        if overlaps(&g.bbox, &region) {
                            with_brush(ctx, brush, t, g.transform, g.bbox, (w, h), depth, |ctx| {
                                ctx.fill_path(&g.outline.path)
                            });
                        }
                    }
                }
            }
            // Only in top-level page lists, never in a tiling cell.
            Item::Deferred { .. } => {}
            Item::Image { image, transform } => {
                if overlaps(&en.bbox, &region) {
                    let dev = Rect::new(0.0, 0.0, w as f64, h as f64);
                    if let Some(p) = image.prepare(t * *transform, dev) {
                        let (iw, ih) = (p.image.width, p.image.height);
                        if iw <= u16::MAX as u32 && ih <= u16::MAX as u32 {
                            let data = p.image.data.data().to_vec();
                            let pix = Pixmap::from_parts(
                                data,
                                iw as u16,
                                ih as u16,
                                PixelMetadata {
                                    may_have_transparency: true,
                                    alpha_type: pdfrust_core::peniko::ImageAlphaType::AlphaPremultiplied,
                                },
                            );
                            ctx.set_transform(p.transform);
                            ctx.set_paint_transform(Affine::IDENTITY);
                            ctx.set_paint(Image {
                                image: ImageSource::Pixmap(Arc::new(pix)),
                                sampler: ImageSampler {
                                    x_extend: Extend::Pad,
                                    y_extend: Extend::Pad,
                                    quality: if p.quality == ImageQuality::Low { ImageQuality::Low } else { ImageQuality::Medium },
                                    alpha: 1.0,
                                },
                            });
                            ctx.fill_rect(&Rect::new(0.0, 0.0, iw as f64, ih as f64));
                        }
                    }
                }
            }
        }
        i += 1;
    }
    while open.pop().is_some() {
        ctx.pop_layer();
    }
}

fn max_factor(t: &Affine) -> f64 {
    let c = t.as_coeffs();
    (c[0] * c[0] + c[1] * c[1]).sqrt().max((c[2] * c[2] + c[3] * c[3]).sqrt())
}

#[cfg(test)]
mod print_measure {
    /// How long this rasterizer takes for whole pages at 600 dpi, to compare
    /// with the GPU path printing uses (`pdfrust --print-test`). It does not
    /// draw shadings or deferred (large) images, so it is not a candidate
    /// for printing; only the time is of interest. Printed with
    /// `cargo test -p pdfrust-scene --release cpu_page_at_600_dpi -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn cpu_page_at_600_dpi() {
        use pdfrust_core::kurbo::Affine;
        use pdfrust_core::PageSource;
        for name in ["text.pdf", "vectors.pdf", "transparency.pdf"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name);
            let doc = crate::Document::open(path).unwrap();
            let page = doc.load_page_list(0).unwrap();
            let size = doc.page_size(0);
            let s = 600.0 / 72.0;
            let (w, h) = ((size.width * s) as u16, (size.height * s) as u16);
            let mut times = Vec::new();
            for _ in 0..3 {
                let t0 = std::time::Instant::now();
                let px = super::rasterize(page.display_list(), w, h, &[Affine::scale(s)]);
                times.push(t0.elapsed().as_secs_f64() * 1e3);
                assert_eq!(px.len(), w as usize * h as usize * 4);
            }
            times.sort_by(f64::total_cmp);
            println!("{name}: {w}x{h} at 600 dpi on the CPU: min {:.0} ms, median {:.0} ms", times[0], times[1]);
        }
    }
}
