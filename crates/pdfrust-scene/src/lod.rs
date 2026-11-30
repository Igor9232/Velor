//! Level of detail: what to draw for filled items smaller than a pixel.
//!
//! A big-format page shown whole (or its preview) can hold hundreds of
//! thousands of glyphs and shapes that each cover a fraction of a pixel. Their
//! outlines cannot be seen at that size, only how much ink they add to a
//! pixel, yet each costs dozens of path segments. Such an item is drawn as
//! the rectangle of its bounding box, made as transparent as the box is
//! empty: the same ink over the same area, so every pixel gets (nearly) the
//! coverage it would get from the real outline, for a fraction of the work.
//!
//! Strokes are left alone. Vello widens them on the GPU, so a stroke costs
//! no more segments than its path has, and what a stroker makes of a line
//! that is wider than the shape it follows is not something a formula
//! predicts: standing in for the outlines of circles a third of a pixel wide
//! with boxes of "length x width" ink put five times too much ink on a test
//! page (`testdata/vectors.pdf` at 10 %).

use pdfrust_core::kurbo::{Affine, PathEl, Point, Rect};

/// Glyphs whose bounding box is smaller than this (device pixels, longer
/// side) are drawn as coverage rectangles.
pub(crate) const GLYPH_PX: f64 = 1.5;
/// Same for filled paths.
pub(crate) const SHAPE_PX: f64 = 1.0;
/// Items covering less than this much of one pixel are not drawn at all
/// (below one step of 8-bit alpha).
const INVISIBLE_PX2: f64 = 1.0 / 300.0;
/// Paths with fewer elements than this are cheaper drawn as they are.
pub(crate) const MIN_FILL_ELEMENTS: usize = 6;

/// `PDFRUST_NO_LOD=1` draws every item with its real outline (to compare).
pub(crate) fn disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("PDFRUST_NO_LOD").is_some())
}

/// Longer side of `r` (list space) in device pixels under `t`; infinite
/// when level of detail is switched off, so nothing counts as small.
#[cfg(test)]
#[inline]
pub(crate) fn device_extent(t: &Affine, r: &Rect) -> f64 {
    if disabled() {
        return f64::INFINITY;
    }
    extent(t, r)
}

/// [`device_extent`] without the switch (for callers that checked
/// [`disabled`] once).
#[inline]
pub(crate) fn extent(t: &Affine, r: &Rect) -> f64 {
    let c = t.as_coeffs();
    let (w, h) = (r.width(), r.height());
    (c[0].abs() * w + c[2].abs() * h).max(c[1].abs() * w + c[3].abs() * h)
}

/// Area enclosed by a path, in its own coordinates: the control polygon,
/// net of holes (subpaths wound the other way), each subpath closed.
pub(crate) fn enclosed_area(els: impl Iterator<Item = PathEl>) -> f64 {
    let mut area2 = 0.0;
    let mut start = Point::ZERO;
    let mut last = Point::ZERO;
    let mut edge = |a: Point, b: Point| area2 += a.x * b.y - b.x * a.y;
    for el in els {
        match el {
            PathEl::MoveTo(p) => {
                edge(last, start);
                start = p;
                last = p;
            }
            PathEl::LineTo(p) => {
                edge(last, p);
                last = p;
            }
            PathEl::QuadTo(a, p) => {
                edge(last, a);
                edge(a, p);
                last = p;
            }
            PathEl::CurveTo(a, b, p) => {
                edge(last, a);
                edge(a, b);
                edge(b, p);
                last = p;
            }
            PathEl::ClosePath => {
                edge(last, start);
                last = start;
            }
        }
    }
    edge(last, start);
    area2.abs() * 0.5
}

/// How opaque the bounding box of a filled item must be drawn to carry the
/// item's ink: `area` (list space) relative to `bbox` (list space). `None`
/// when the item would add nothing visible under `t`.
pub(crate) fn fill_alpha(bbox: Rect, area: f64, t: &Affine) -> Option<f32> {
    let box_area = bbox.width() * bbox.height();
    if !(box_area > 0.0) || !(area > 0.0) {
        return None;
    }
    let area = area.min(box_area);
    if area * t.determinant().abs() < INVISIBLE_PX2 {
        return None;
    }
    Some((area / box_area) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::{BezPath, Circle, Shape};

    fn els(p: &BezPath) -> impl Iterator<Item = PathEl> + '_ {
        p.elements().iter().copied()
    }

    #[test]
    fn enclosed_area_of_simple_shapes() {
        let rect = Rect::new(1.0, 2.0, 4.0, 4.0).to_path(0.1);
        assert!((enclosed_area(els(&rect)) - 6.0).abs() < 1e-9);

        // An unclosed triangle is filled as if closed.
        let mut tri = BezPath::new();
        tri.move_to((10.0, 10.0));
        tri.line_to((14.0, 10.0));
        tri.line_to((14.0, 13.0));
        assert!((enclosed_area(els(&tri)) - 6.0).abs() < 1e-9);

        // A ring: the hole (opposite winding) is subtracted.
        let mut ring = Rect::new(0.0, 0.0, 10.0, 10.0).to_path(0.1);
        let mut hole = BezPath::new();
        hole.move_to((2.0, 2.0));
        hole.line_to((2.0, 8.0));
        hole.line_to((8.0, 8.0));
        hole.line_to((8.0, 2.0));
        hole.close_path();
        ring.extend(hole);
        assert!((enclosed_area(els(&ring)) - 64.0).abs() < 1e-9);

        // Two separate squares away from the origin add up.
        let mut two = Rect::new(100.0, 100.0, 102.0, 102.0).to_path(0.1);
        two.extend(Rect::new(200.0, 50.0, 203.0, 53.0).to_path(0.1));
        assert!((enclosed_area(els(&two)) - 13.0).abs() < 1e-9);

        // A circle's control polygon overestimates a little.
        let circle = Circle::new((5.0, 5.0), 1.0).to_path(0.01);
        let a = enclosed_area(els(&circle));
        assert!(a > 3.1 && a < 3.6, "{a}");
    }

    #[test]
    fn fill_alpha_is_the_ink_share_of_the_box() {
        let bbox = Rect::new(10.0, 20.0, 14.0, 22.0);
        assert_eq!(fill_alpha(bbox, 2.0, &Affine::scale(0.2)), Some(0.25));
        // More ink than the box can hold: opaque.
        assert_eq!(fill_alpha(bbox, 100.0, &Affine::scale(0.2)), Some(1.0));
        // Far below one alpha step of a pixel: nothing.
        assert!(fill_alpha(bbox, 2.0, &Affine::scale(0.01)).is_none());
        assert!(fill_alpha(Rect::new(0.0, 0.0, 0.0, 5.0), 1.0, &Affine::IDENTITY).is_none());
    }

    #[test]
    fn device_extent_follows_the_transform() {
        let r = Rect::new(0.0, 0.0, 10.0, 4.0);
        assert!((device_extent(&Affine::scale(0.1), &r) - 1.0).abs() < 1e-12);
        assert!((device_extent(&Affine::rotate(std::f64::consts::FRAC_PI_2), &r) - 10.0).abs() < 1e-9);
    }
}
