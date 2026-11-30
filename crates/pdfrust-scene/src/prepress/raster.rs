//! A small CPU coverage rasterizer for the output preview: the area of every
//! pixel a path covers (signed-area accumulation, as in font-rs), with the
//! nonzero or even-odd rule, inside a pixel rectangle.
//!
//! Coverage is exact where the winding number is constant inside a pixel;
//! at edges where it changes within a pixel (overlapping contours of
//! opposite direction meeting there) it is the absolute value of the mean
//! winding number, clamped (nonzero) or folded (even-odd).

use hayro_interpret::FillRule;
use pdfrust_core::kurbo::{self, BezPath, PathEl, Point, Rect};

/// A rectangle of whole pixels, `x0..x1`, `y0..y1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub(crate) struct IRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl IRect {
    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    /// The pixels `r` touches.
    pub fn outer(r: Rect) -> Self {
        let f = |v: f64, up: bool| {
            if !v.is_finite() {
                return if v > 0.0 { i32::MAX / 4 } else { i32::MIN / 4 };
            }
            let v = if up { v.ceil() } else { v.floor() };
            v.clamp(i32::MIN as f64 / 4.0, i32::MAX as f64 / 4.0) as i32
        };
        Self { x0: f(r.x0, false), y0: f(r.y0, false), x1: f(r.x1, true), y1: f(r.y1, true) }
    }

    pub fn w(&self) -> usize {
        (self.x1 - self.x0).max(0) as usize
    }

    pub fn h(&self) -> usize {
        (self.y1 - self.y0).max(0) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    pub fn intersect(&self, o: &IRect) -> IRect {
        IRect { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) }
    }

    pub fn area(&self) -> usize {
        self.w() * self.h()
    }
}

/// Coverage (0..1) of the pixels of `bounds`, row by row.
#[derive(Debug, Clone, Default)]
pub(crate) struct Coverage {
    pub bounds: IRect,
    pub data: Vec<f32>,
}

impl Coverage {
    /// Coverage at pixel `(x, y)` (0 outside `bounds`).
    pub fn at(&self, x: i32, y: i32) -> f32 {
        if x < self.bounds.x0 || y < self.bounds.y0 || x >= self.bounds.x1 || y >= self.bounds.y1 {
            return 0.0;
        }
        self.data[(y - self.bounds.y0) as usize * self.bounds.w() + (x - self.bounds.x0) as usize]
    }
}

/// Scratch memory of the rasterizer.
#[derive(Default)]
pub(crate) struct Rasterizer {
    acc: Vec<f32>,
}

/// Flattening tolerance, pixels.
const TOLERANCE: f64 = 0.2;

impl Rasterizer {
    /// The coverage of `path` (in pixels) inside `bounds` into `out`.
    /// `false` (and `out` empty) when nothing of it is inside.
    pub fn fill(&mut self, path: &BezPath, rule: FillRule, bounds: IRect, out: &mut Coverage) -> bool {
        let bbox = path.control_box();
        let b = IRect::outer(bbox).intersect(&bounds);
        out.bounds = b;
        out.data.clear();
        if b.is_empty() || !(bbox.x0.is_finite() && bbox.y0.is_finite() && bbox.x1.is_finite() && bbox.y1.is_finite()) {
            out.bounds = IRect::default();
            return false;
        }
        if let Some(r) = axis_rect(path) {
            rect_coverage(r, b, out);
            return true;
        }
        let (w, h) = (b.w(), b.h());
        let stride = w + 2;
        self.acc.clear();
        self.acc.resize(stride * h, 0.0);
        let origin = Point::new(b.x0 as f64, b.y0 as f64);
        let mut acc = Acc { a: &mut self.acc, w: w as f64, h, stride };
        let mut start = Point::ZERO;
        let mut last = Point::ZERO;
        let mut open = false;
        kurbo::flatten(path.iter(), TOLERANCE, |el| match el {
            PathEl::MoveTo(p) => {
                if open {
                    acc.line(last - origin.to_vec2(), start - origin.to_vec2());
                }
                start = p;
                last = p;
                open = true;
            }
            PathEl::LineTo(p) => {
                acc.line(last - origin.to_vec2(), p - origin.to_vec2());
                last = p;
                open = true;
            }
            PathEl::ClosePath => {
                if open {
                    acc.line(last - origin.to_vec2(), start - origin.to_vec2());
                }
                last = start;
                open = false;
            }
            _ => {}
        });
        if open {
            acc.line(last - origin.to_vec2(), start - origin.to_vec2());
        }
        out.data.reserve(w * h);
        for row in self.acc.chunks_exact(stride) {
            let mut s = 0.0f32;
            for &v in &row[..w] {
                s += v;
                let c = match rule {
                    FillRule::NonZero => s.abs().min(1.0),
                    FillRule::EvenOdd => {
                        let m = s.abs() % 2.0;
                        if m > 1.0 { 2.0 - m } else { m }
                    }
                };
                out.data.push(c);
            }
        }
        true
    }
}

/// The rectangle a path is, if it is one rectangle with axis-parallel edges.
fn axis_rect(path: &BezPath) -> Option<Rect> {
    let els = path.elements();
    let pts: [Point; 4] = match els {
        [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d)]
        | [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d), PathEl::ClosePath] => [*a, *b, *c, *d],
        [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d), PathEl::LineTo(e)]
        | [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d), PathEl::LineTo(e), PathEl::ClosePath]
            if (*a - *e).hypot() < 1e-9 =>
        {
            [*a, *b, *c, *d]
        }
        _ => return None,
    };
    const E: f64 = 1e-9;
    let horizontal_first = (pts[0].y - pts[1].y).abs() < E
        && (pts[1].x - pts[2].x).abs() < E
        && (pts[2].y - pts[3].y).abs() < E
        && (pts[3].x - pts[0].x).abs() < E;
    let vertical_first = (pts[0].x - pts[1].x).abs() < E
        && (pts[1].y - pts[2].y).abs() < E
        && (pts[2].x - pts[3].x).abs() < E
        && (pts[3].y - pts[0].y).abs() < E;
    (horizontal_first || vertical_first).then(|| {
        let r = Rect::from_points(pts[0], pts[2]);
        Rect::new(r.x0.min(r.x1), r.y0.min(r.y1), r.x0.max(r.x1), r.y0.max(r.y1))
    })
}

fn overlap(a0: f64, a1: f64, b0: f64, b1: f64) -> f32 {
    (a1.min(b1) - a0.max(b0)).max(0.0) as f32
}

/// Exact coverage of an axis-parallel rectangle.
pub(crate) fn rect_coverage(r: Rect, b: IRect, out: &mut Coverage) {
    out.bounds = b;
    out.data.clear();
    let cx: Vec<f32> = (b.x0..b.x1).map(|x| overlap(x as f64, x as f64 + 1.0, r.x0, r.x1)).collect();
    for y in b.y0..b.y1 {
        let cy = overlap(y as f64, y as f64 + 1.0, r.y0, r.y1);
        out.data.extend(cx.iter().map(|c| c * cy));
    }
}

/// The accumulation buffer of one fill.
struct Acc<'a> {
    a: &'a mut [f32],
    /// Width in pixels (columns `0..w` are accumulated; contributions to
    /// the right of the area go to column `w`, which is not).
    w: f64,
    h: usize,
    stride: usize,
}

impl Acc<'_> {
    /// Add the signed area of segment `p0 -> p1` (area coordinates). Parts
    /// left of the area count at its left edge, parts right of it at its
    /// right edge.
    fn line(&mut self, p0: Point, p1: Point) {
        // Non-finite points (NaN slips through `control_box`, whose min/max
        // ignore it) would poison every following pixel of the scanline.
        if !(p0.x.is_finite() && p0.y.is_finite() && p1.x.is_finite() && p1.y.is_finite()) {
            return;
        }
        if (p0.y - p1.y).abs() < 1e-12 {
            return;
        }
        // Split where the segment crosses x = 0 and x = w, so every piece is
        // inside, left or right of the area; the outside pieces are moved
        // onto the edge (straight down it).
        let mut ts = [0.0, 1.0, 1.0, 1.0];
        let mut n = 1;
        let dx = p1.x - p0.x;
        if dx.abs() > 1e-12 {
            for edge in [0.0, self.w] {
                let t = (edge - p0.x) / dx;
                if t > 0.0 && t < 1.0 {
                    ts[n] = t;
                    n += 1;
                }
            }
        }
        ts[n] = 1.0;
        ts[..=n].sort_by(f64::total_cmp);
        for i in 0..n {
            let a = p0.lerp(p1, ts[i]);
            let b = p0.lerp(p1, ts[i + 1]);
            let clamp = |p: Point| Point::new(p.x.clamp(0.0, self.w), p.y);
            self.segment(clamp(a), clamp(b));
        }
    }

    /// cf. font-rs `Raster::draw_line`; `x` within `0..=w`.
    fn segment(&mut self, p0: Point, p1: Point) {
        let (dir, p0, p1) = if p0.y < p1.y { (1.0f32, p0, p1) } else { (-1.0f32, p1, p0) };
        let (x0p, y0p, x1p, y1p) = (p0.x as f32, p0.y as f32, p1.x as f32, p1.y as f32);
        // The test is done in f32: an f64 difference above any epsilon can
        // still be 0 once cast (0 / 0 = NaN for every pixel to the right).
        let dy_total = y1p - y0p;
        if !(dy_total > 0.0) || !(x0p.is_finite() && x1p.is_finite() && y0p.is_finite() && y1p.is_finite()) {
            return;
        }
        let dxdy = (x1p - x0p) / dy_total;
        if !dxdy.is_finite() {
            return;
        }
        let wmax = self.w as f32;
        let mut x = x0p;
        if y0p < 0.0 {
            x -= y0p * dxdy;
        }
        // `x` must stay inside the area: the column indices below assume
        // `0 <= x <= w` (rounding in the step above can leave it outside).
        x = x.clamp(0.0, wmax);
        let ystart = y0p.max(0.0) as usize;
        let yend = (self.h as f32).min(y1p.ceil()).max(0.0) as usize;
        for y in ystart..yend {
            let line = y * self.stride;
            let dy = ((y + 1) as f32).min(y1p) - (y as f32).max(y0p);
            let xnext = (x + dxdy * dy).clamp(0.0, wmax);
            let d = dy * dir;
            let (xa, xb) = if x < xnext { (x, xnext) } else { (xnext, x) };
            let xa_floor = xa.floor();
            let xai = xa_floor as i64;
            let xb_ceil = xb.ceil();
            let xbi = xb_ceil as i64;
            let base = line as i64;
            let idx = |i: i64| (base + i) as usize;
            if xbi <= xai + 1 {
                let xmf = 0.5 * (x + xnext) - xa_floor;
                self.a[idx(xai)] += d - d * xmf;
                self.a[idx(xai + 1)] += d * xmf;
            } else {
                let s = (xb - xa).recip();
                let x0f = xa - xa_floor;
                let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
                let x1f = xb - xb_ceil + 1.0;
                let am = 0.5 * s * x1f * x1f;
                self.a[idx(xai)] += d * a0;
                if xbi == xai + 2 {
                    self.a[idx(xai + 1)] += d * (1.0 - a0 - am);
                } else {
                    let a1 = s * (1.5 - x0f);
                    self.a[idx(xai + 1)] += d * (a1 - a0);
                    for xi in xai + 2..xbi - 1 {
                        self.a[idx(xi)] += d * s;
                    }
                    let a2 = a1 + (xbi - xai - 3) as f32 * s;
                    self.a[idx(xbi - 1)] += d * (1.0 - a2 - am);
                }
                self.a[idx(xbi)] += d * am;
            }
            x = xnext;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::Shape;

    fn cov(path: &BezPath, rule: FillRule, b: IRect) -> Coverage {
        let mut r = Rasterizer::default();
        let mut out = Coverage::default();
        r.fill(path, rule, b, &mut out);
        out
    }

    #[test]
    fn rectangles_and_triangles_cover_their_area() {
        // A rotated square (not an axis rectangle): total coverage = area.
        let mut p = BezPath::new();
        p.move_to((10.0, 2.0));
        p.line_to((18.0, 10.0));
        p.line_to((10.0, 18.0));
        p.line_to((2.0, 10.0));
        p.close_path();
        let c = cov(&p, FillRule::NonZero, IRect::new(0, 0, 20, 20));
        let total: f32 = c.data.iter().sum();
        assert!((total - 128.0).abs() < 0.05, "{total}");
        assert!((c.at(10, 10) - 1.0).abs() < 1e-5);
        assert_eq!(c.at(0, 0), 0.0);
        // Clipped to a smaller area: only the inside counts.
        let c = cov(&p, FillRule::NonZero, IRect::new(10, 0, 20, 20));
        let total: f32 = c.data.iter().sum();
        assert!((total - 64.0).abs() < 0.05, "{total}");
        // An axis rectangle with fractional edges.
        let r = Rect::new(1.5, 1.25, 4.5, 3.75).to_path(0.1);
        let c = cov(&r, FillRule::NonZero, IRect::new(0, 0, 8, 8));
        let total: f32 = c.data.iter().sum();
        assert!((total - 7.5).abs() < 1e-4, "{total}");
        assert!((c.at(1, 1) - 0.375).abs() < 1e-6);
    }

    #[test]
    fn fill_rules_and_holes() {
        // Two nested squares in the same direction: a hole with even-odd only.
        let mut p = BezPath::new();
        for (a, b) in [(0.0, 10.0), (3.0, 7.0)] {
            p.move_to((a, a));
            p.line_to((b, a));
            p.line_to((b, b));
            p.line_to((a, b));
            p.close_path();
        }
        let nz = cov(&p, FillRule::NonZero, IRect::new(0, 0, 10, 10));
        let eo = cov(&p, FillRule::EvenOdd, IRect::new(0, 0, 10, 10));
        assert!((nz.at(5, 5) - 1.0).abs() < 1e-5);
        assert!(eo.at(5, 5).abs() < 1e-5);
        assert!((eo.at(1, 1) - 1.0).abs() < 1e-5);
        // Partly outside to the left and right: still the right area.
        let mut q = BezPath::new();
        q.move_to((-5.0, 0.0));
        q.line_to((25.0, 0.0));
        q.line_to((25.0, 4.0));
        q.line_to((-5.0, 8.0));
        q.close_path();
        let c = cov(&q, FillRule::NonZero, IRect::new(0, 0, 20, 10));
        // Trapezoid from x=-5..25 with heights 8 -> 4: at x the height is
        // 8 - 4 (x + 5) / 30; integrated over 0..20.
        let expect: f64 = (0..2000).map(|i| { let x = i as f64 * 0.01 + 0.005; 8.0 - 4.0 * (x + 5.0) / 30.0 }).sum::<f64>() * 0.01;
        let total: f32 = c.data.iter().sum();
        assert!((total as f64 - expect).abs() < 0.05, "{total} vs {expect}");
    }

    fn finite_and_bounded(c: &Coverage) -> bool {
        c.data.iter().all(|v| v.is_finite() && (0.0..=1.0 + 1e-4).contains(v))
    }

    /// Edges that start far above the area with a steep slope, land exactly
    /// on its sides, or differ in y only below f32 precision used to index
    /// outside the scanline (panic) or divide 0 by 0 (NaN coverage).
    #[test]
    fn degenerate_edges_neither_panic_nor_poison() {
        let b = IRect::new(0, 0, 64, 64);
        // A sliver from far above: the start x moved to y = 0 rounds outside.
        let mut p = BezPath::new();
        p.move_to((63.999_999_9, -1.0e7));
        p.line_to((64.0, 40.0));
        p.line_to((0.000_000_1, 40.0));
        p.close_path();
        let c = cov(&p, FillRule::NonZero, b);
        assert!(finite_and_bounded(&c));
        // Nearly horizontal edges at a large y offset: equal once in f32.
        let mut p = BezPath::new();
        p.move_to((0.0, 30.000_000_1));
        p.line_to((64.0, 30.000_000_2));
        p.line_to((64.0, 50.0));
        p.line_to((0.0, 50.0));
        p.close_path();
        let c = cov(&p, FillRule::EvenOdd, b);
        assert!(finite_and_bounded(&c));
        let total: f32 = c.data.iter().sum();
        assert!((total - 64.0 * 20.0).abs() < 0.5, "{total}");
        // A NaN point: ignored, not spread over the row.
        let mut p = BezPath::new();
        p.move_to((10.0, 10.0));
        p.line_to((f64::NAN, 20.0));
        p.line_to((20.0, 30.0));
        p.line_to((5.0, 30.0));
        p.close_path();
        let c = cov(&p, FillRule::NonZero, b);
        assert!(finite_and_bounded(&c));
        // Huge but finite coordinates far outside on both sides.
        let mut p = BezPath::new();
        p.move_to((-1.0e30, -1.0e30));
        p.line_to((1.0e30, 5.0));
        p.line_to((-1.0e30, 1.0e30));
        p.close_path();
        let c = cov(&p, FillRule::NonZero, b);
        assert!(finite_and_bounded(&c));
        // Fuzz: random steep and shallow triangles around the area.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        for _ in 0..2000 {
            let mut p = BezPath::new();
            let mut pt = || {
                let s = if rnd() < 0.2 { 1.0e6 } else { 100.0 };
                ((rnd() - 0.3) * s, (rnd() - 0.3) * s)
            };
            p.move_to(pt());
            p.line_to(pt());
            p.line_to(pt());
            p.close_path();
            let c = cov(&p, if rnd() < 0.5 { FillRule::NonZero } else { FillRule::EvenOdd }, b);
            assert!(finite_and_bounded(&c));
        }
    }
}
