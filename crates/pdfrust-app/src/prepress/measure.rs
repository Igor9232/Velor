//! Measuring on a page: distances and rectangles in the page's own space
//! (points, `/UserUnit` already applied), optionally snapped to the page
//! boxes.

use pdfrust_core::kurbo::Point;
use pdfrust_scene::prepress::PageBoxes;

pub const MM_PER_PT: f64 = 25.4 / 72.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Line,
    Rect,
    /// A polyline through clicked points (its length).
    Perimeter,
    /// A polygon through clicked points (its area and perimeter).
    Area,
    /// Three clicked points, the vertex second.
    Angle,
}

impl Mode {
    /// Measured by clicking points one by one (else by dragging).
    pub fn multi(self) -> bool {
        matches!(self, Mode::Perimeter | Mode::Area | Mode::Angle)
    }

    /// Points a finished measurement has at least.
    pub fn min_points(self) -> usize {
        match self {
            Mode::Area | Mode::Angle => 3,
            _ => 2,
        }
    }
}

/// A measurement through several clicked points, page space.
#[derive(Debug, Clone, PartialEq)]
pub struct PointPath {
    pub page: usize,
    pub mode: Mode,
    pub points: Vec<Point>,
    /// Where the next point would go (the pointer), while not done.
    pub hover: Option<Point>,
    pub done: bool,
}

impl PointPath {
    pub fn new(page: usize, mode: Mode, first: Point) -> Self {
        Self { page, mode, points: vec![first], hover: None, done: false }
    }

    /// The points as drawn and measured: the clicked ones and, while not
    /// done, the pointer.
    pub fn shown(&self) -> Vec<Point> {
        let mut p = self.points.clone();
        if !self.done {
            if let Some(h) = self.hover {
                if p.last() != Some(&h) {
                    p.push(h);
                }
            }
        }
        p
    }

    pub fn can_finish(&self) -> bool {
        self.points.len() >= self.mode.min_points()
    }

    /// Add a clicked point; an angle is done with its third. Returns
    /// whether the path is done.
    pub fn add(&mut self, p: Point) -> bool {
        if self.done {
            return true;
        }
        if self.points.last() != Some(&p) {
            self.points.push(p);
        }
        if self.mode == Mode::Angle && self.points.len() >= 3 {
            self.points.truncate(3);
            self.done = true;
        }
        self.done
    }

    /// Finish (Enter, double click): `false` with too few points.
    pub fn finish(&mut self) -> bool {
        if self.can_finish() {
            self.done = true;
            self.hover = None;
        }
        self.done
    }

    pub fn closed(&self) -> bool {
        self.mode == Mode::Area
    }

    /// The angle at the second point, degrees 0..=180.
    pub fn angle_deg(&self) -> Option<f64> {
        let p = self.shown();
        if p.len() < 3 {
            return None;
        }
        pdfrust_scene::prepress::angle_at(p[1], p[0], p[2])
    }

    /// Length (closed: perimeter) in page units.
    pub fn length_pt(&self) -> f64 {
        let p = self.shown();
        let n = p.len();
        let segs = if self.closed() && n > 2 { n } else { n.saturating_sub(1) };
        (0..segs).map(|i| (p[(i + 1) % n] - p[i]).hypot()).sum()
    }

    /// Area in square page units.
    pub fn area_pt2(&self) -> f64 {
        pdfrust_scene::prepress::polygon_area(&self.shown())
    }
}

/// A measurement on one page, in its own page space (points, y down). Page
/// space already includes `/UserUnit` (`Document::page_size`), so it is not
/// applied again here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measurement {
    pub page: usize,
    pub a: Point,
    pub b: Point,
    pub mode: Mode,
}

impl Measurement {
    /// Width and height in points.
    pub fn size_pt(&self) -> (f64, f64) {
        ((self.b.x - self.a.x).abs(), (self.b.y - self.a.y).abs())
    }

    /// Length of the line in points.
    pub fn length_pt(&self) -> f64 {
        let (w, h) = self.size_pt();
        w.hypot(h)
    }

    /// Angle of the line in degrees, counter-clockwise from the page's x
    /// axis (y up, as on paper).
    pub fn angle_deg(&self) -> f64 {
        let (dx, dy) = (self.b.x - self.a.x, -(self.b.y - self.a.y));
        if dx == 0.0 && dy == 0.0 {
            return 0.0;
        }
        dy.atan2(dx).to_degrees()
    }
}

/// A length in the three units shown.
pub struct Units {
    pub mm: f64,
    pub pt: f64,
    pub inch: f64,
}

pub fn units(pt: f64) -> Units {
    Units { mm: pt * MM_PER_PT, pt, inch: pt / 72.0 }
}

/// `p` moved onto the nearest box edge (each axis on its own) when one is
/// within `tolerance` page units.
pub fn snap(p: Point, boxes: &PageBoxes, tolerance: f64) -> Point {
    let mut xs: Vec<f64> = vec![0.0, boxes.page.width];
    let mut ys: Vec<f64> = vec![0.0, boxes.page.height];
    for b in &boxes.boxes {
        xs.extend([b.rect.x0, b.rect.x1]);
        ys.extend([b.rect.y0, b.rect.y1]);
    }
    let near = |v: f64, edges: &[f64]| {
        edges
            .iter()
            .map(|e| (e, (e - v).abs()))
            .filter(|(_, d)| *d <= tolerance)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(v, |(e, _)| *e)
    };
    Point::new(near(p.x, &xs), near(p.y, &ys))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::{Rect, Size};
    use pdfrust_scene::prepress::{BoxKind, PageBox};

    fn boxes() -> PageBoxes {
        let b = |kind, r: Rect| PageBox { kind, pdf: r, rect: r, explicit: true };
        PageBoxes {
            boxes: [
                b(BoxKind::Media, Rect::new(-9.0, -9.0, 609.0, 851.0)),
                b(BoxKind::Crop, Rect::new(0.0, 0.0, 600.0, 842.0)),
                b(BoxKind::Bleed, Rect::new(0.0, 0.0, 600.0, 842.0)),
                b(BoxKind::Trim, Rect::new(8.5, 8.5, 591.5, 833.5)),
                b(BoxKind::Art, Rect::new(30.0, 30.0, 570.0, 812.0)),
            ],
            user_unit: 1.0,
            rotate: 0,
            page: Size::new(600.0, 842.0),
        }
    }

    #[test]
    fn lengths_in_units_and_user_unit() {
        let m = Measurement { page: 0, a: Point::new(0.0, 0.0), b: Point::new(72.0, 0.0), mode: Mode::Line };
        let u = units(m.length_pt());
        assert!((u.mm - 25.4).abs() < 1e-9 && (u.pt - 72.0).abs() < 1e-12 && (u.inch - 1.0).abs() < 1e-12);
        assert_eq!(m.angle_deg(), 0.0);
        // 3-4-5 triangle, going up the page: 53.13 degrees.
        let m = Measurement { a: Point::new(10.0, 50.0), b: Point::new(40.0, 10.0), ..m };
        assert!((m.length_pt() - 50.0).abs() < 1e-9);
        assert!((m.angle_deg() - 53.130102).abs() < 1e-5);
        let m = Measurement { mode: Mode::Rect, ..m };
        assert_eq!(m.size_pt(), (30.0, 40.0));
    }

    /// A `/UserUnit 2` page with MediaBox [0 0 100 200] is 200 x 400 pt in
    /// page space; measuring its full diagonal box gives exactly that, not
    /// twice it (page space already includes the unit).
    #[test]
    fn user_unit_page_measures_once() {
        use pdfrust_core::PageSource as _;
        let bytes = crate::print::raster::one_page_pdf_with("", 100, 200, "/UserUnit 2");
        let doc = pdfrust_scene::Document::from_bytes(std::sync::Arc::new(bytes)).expect("parse");
        let size = doc.page_size(0);
        assert!((size.width - 200.0).abs() < 1e-6 && (size.height - 400.0).abs() < 1e-6, "{size:?}");
        let b = doc.page_boxes(0).expect("boxes");
        assert_eq!(b.user_unit, 2.0);
        let media = b.get(pdfrust_scene::prepress::BoxKind::Media).rect;
        let m = Measurement { page: 0, a: Point::new(media.x0, media.y0), b: Point::new(media.x1, media.y1), mode: Mode::Rect };
        let (w, h) = m.size_pt();
        assert!((w - 200.0).abs() < 1e-6 && (h - 400.0).abs() < 1e-6, "{w} x {h}");
        let (mw, mh) = (units(w).mm, units(h).mm);
        assert!((mw - 70.5556).abs() < 1e-3 && (mh - 141.1111).abs() < 1e-3, "{mw} x {mh} mm");
    }

    #[test]
    fn point_paths_measure_length_area_and_angle() {
        let mut p = PointPath::new(0, Mode::Area, Point::new(0.0, 0.0));
        assert!(!p.finish(), "one point is no area");
        p.add(Point::new(72.0, 0.0));
        p.hover = Some(Point::new(72.0, 72.0));
        // The pointer counts while measuring: a triangle.
        assert!((p.area_pt2() - 72.0 * 72.0 / 2.0).abs() < 1e-9);
        p.add(Point::new(72.0, 72.0));
        p.add(Point::new(0.0, 72.0));
        assert!(p.finish() && p.done && p.hover.is_none());
        assert!((p.area_pt2() - 5184.0).abs() < 1e-9);
        assert!((p.length_pt() - 288.0).abs() < 1e-9, "closed: the perimeter");
        let mut l = PointPath::new(0, Mode::Perimeter, Point::new(0.0, 0.0));
        l.add(Point::new(30.0, 40.0));
        l.add(Point::new(30.0, 40.0)); // a double click adds nothing
        assert_eq!(l.points.len(), 2);
        assert!(l.finish() && (l.length_pt() - 50.0).abs() < 1e-9);
        let mut a = PointPath::new(0, Mode::Angle, Point::new(10.0, 0.0));
        assert!(!a.add(Point::new(0.0, 0.0)));
        assert!(a.add(Point::new(0.0, 10.0)), "an angle is done with its third point");
        assert!((a.angle_deg().unwrap() - 90.0).abs() < 1e-9);
        assert!(Mode::Angle.multi() && !Mode::Rect.multi());
    }

    #[test]
    fn snapping_to_box_edges() {
        let b = boxes();
        // Near the trim box corner: both axes snap.
        assert_eq!(snap(Point::new(10.0, 7.0), &b, 2.0), Point::new(8.5, 8.5));
        // Only x is near an edge.
        assert_eq!(snap(Point::new(591.0, 400.0), &b, 2.0), Point::new(591.5, 400.0));
        // Nothing within the tolerance.
        assert_eq!(snap(Point::new(300.0, 400.0), &b, 2.0), Point::new(300.0, 400.0));
        // The nearest of two edges wins.
        assert_eq!(snap(Point::new(1.0, 300.0), &b, 10.0).x, 0.0);
    }
}
