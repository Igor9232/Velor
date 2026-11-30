//! Calibrated measurement and snapping.
//!
//! * Viewports (`/VP` of a page, ISO 32000 12.9) with rectilinear measure
//!   dictionaries (`/Measure /Subtype /RL`: `/R` scale ratio text, `/X`,
//!   `/Y`, `/D`, `/A` number format arrays with units and conversion
//!   factors, `/O` origin): distances, perimeters and areas in the
//!   drawing's own units ([`MeasureContext`]). Without a viewport the
//!   context measures in millimetres.
//!   Conversion: page space to default user space (`/UserUnit` and
//!   `/Rotate` undone), `/X`'s first factor for x, `/Y`'s first factor (else
//!   `/X`'s) for y, both read as converting from user space units; the
//!   first factors of `/D` and `/A` convert from X units (and X units
//!   squared). Multi-element formats (feet and inches) are written unit by
//!   unit, the last one with its `/F` and `/D`.
//! * Geometry: polygon area and perimeter, the angle between two segments.
//! * Snapping ([`SnapIndex`]): path endpoints, midpoints of straight
//!   segments, intersections of straight segments near the point, page box
//!   corners and edges, the nearest point of a straight segment; built
//!   from the inspector's recorded page geometry (bounded, cached with it).

use std::sync::Arc;

use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Object};
use pdfrust_core::kurbo::{Affine, PathEl, Point, Rect};
use pdfrust_core::SourceError;

use super::boxes::{BoxKind, PageBoxes};
use super::inspect::{Geom, InspectCache, PageObjects};
use super::info;
use crate::Document;

/// How the last unit of a number format writes fractions (`/F`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FractionStyle {
    /// `/D`: decimal, `precision` = 10^digits.
    Decimal,
    /// `/F`: a fraction with denominator `precision`.
    Fraction,
    /// `/R`: rounded to a whole number.
    Round,
    /// `/T`: truncated to a whole number.
    Truncate,
}

/// One element of a number format array (`/NumberFormat`).
#[derive(Debug, Clone, PartialEq)]
pub struct NumberFormat {
    /// `/U`: the unit label.
    pub unit: String,
    /// `/C`: the factor from the previous unit (or the source) to this one.
    pub factor: f64,
    pub fraction: FractionStyle,
    /// `/D`: 10, 100, ... for decimals, the denominator for fractions.
    pub precision: u32,
    /// `/FD`: keep trailing zeros / do not reduce fractions.
    pub keep_zeros: bool,
    /// `/RT`: thousands separator.
    pub thousands: String,
    /// `/RD`: decimal separator.
    pub decimal: String,
    /// `/PS`, `/SS`: text before and after the label.
    pub prefix_space: String,
    pub suffix_space: String,
    /// `/O /P`: the label comes before the number.
    pub label_first: bool,
}

impl NumberFormat {
    pub fn new(unit: &str, factor: f64, decimals: u32) -> Self {
        Self {
            unit: unit.to_owned(),
            factor,
            fraction: FractionStyle::Decimal,
            precision: 10u32.saturating_pow(decimals),
            keep_zeros: false,
            thousands: ",".into(),
            decimal: ".".into(),
            prefix_space: " ".into(),
            suffix_space: " ".into(),
            label_first: false,
        }
    }

    fn read(d: &Dict<'_>) -> Option<Self> {
        let text = |k: &[u8]| match d.get::<Object<'_>>(k) {
            Some(Object::String(s)) => Some(info::text(s.as_bytes())),
            _ => None,
        };
        let factor = d.get::<f64>(b"C").filter(|c| c.is_finite() && *c != 0.0)?;
        let fraction = match d.get::<Name<'_>>(b"F").as_ref().map(|n| n.as_str()) {
            Some("F") => FractionStyle::Fraction,
            Some("R") => FractionStyle::Round,
            Some("T") => FractionStyle::Truncate,
            _ => FractionStyle::Decimal,
        };
        let precision = d.get::<i64>(b"D").filter(|v| *v > 0).map_or(if fraction == FractionStyle::Fraction { 16 } else { 100 }, |v| v.min(1_000_000) as u32);
        Some(Self {
            unit: text(b"U").unwrap_or_default(),
            factor,
            fraction,
            precision,
            keep_zeros: d.get::<bool>(b"FD").unwrap_or(false),
            thousands: text(b"RT").unwrap_or_else(|| ",".into()),
            decimal: text(b"RD").unwrap_or_else(|| ".".into()),
            prefix_space: text(b"PS").unwrap_or_else(|| " ".into()),
            suffix_space: text(b"SS").unwrap_or_else(|| " ".into()),
            label_first: d.get::<Name<'_>>(b"O").is_some_and(|n| n.as_str() == "P"),
        })
    }

    fn label(&self, number: String) -> String {
        if self.unit.is_empty() {
            number
        } else if self.label_first {
            format!("{}{}{}", self.unit, self.suffix_space, number)
        } else {
            format!("{}{}{}", number, self.prefix_space, self.unit)
        }
    }

    fn group(&self, int: u64) -> String {
        let s = int.to_string();
        if self.thousands.is_empty() {
            return s;
        }
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() {
            if i > 0 && (s.len() - i) % 3 == 0 {
                out.push_str(&self.thousands);
            }
            out.push(c);
        }
        out
    }

    /// The number (already in this unit) as the last element writes it.
    fn number(&self, v: f64) -> String {
        let neg = v < 0.0;
        let v = v.abs();
        let s = match self.fraction {
            FractionStyle::Round => self.group(v.round() as u64),
            FractionStyle::Truncate => self.group(v.trunc() as u64),
            FractionStyle::Decimal => {
                let digits = (self.precision.max(1) as f64).log10().round() as usize;
                let scaled = (v * 10f64.powi(digits as i32)).round();
                let int = (scaled / 10f64.powi(digits as i32)).trunc();
                let frac = scaled - int * 10f64.powi(digits as i32);
                let mut f = if digits > 0 { format!("{:0width$}", frac as u64, width = digits) } else { String::new() };
                if !self.keep_zeros {
                    while f.ends_with('0') {
                        f.pop();
                    }
                }
                if f.is_empty() { self.group(int as u64) } else { format!("{}{}{}", self.group(int as u64), self.decimal, f) }
            }
            FractionStyle::Fraction => {
                let den = self.precision.max(1) as u64;
                let total = (v * den as f64).round() as u64;
                let (int, mut num, mut d) = (total / den, total % den, den);
                if !self.keep_zeros && num > 0 {
                    let g = gcd(num, d);
                    num /= g;
                    d /= g;
                }
                match (int, num) {
                    (_, 0) => self.group(int),
                    (0, _) => format!("{num}/{d}"),
                    _ => format!("{} {num}/{d}", self.group(int)),
                }
            }
        };
        if neg { format!("-{s}") } else { s }
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a.max(1) } else { gcd(b, a % b) }
}

/// Write `v` (in the first element's unit) with a number format array.
pub fn format_value(formats: &[NumberFormat], v: f64) -> String {
    let Some((last, rest)) = formats.split_last() else { return format!("{v:.2}") };
    if rest.is_empty() {
        return last.label(last.number(v));
    }
    // Whole units for all but the last element (feet, then inches).
    let neg = v < 0.0;
    let mut v = v.abs();
    let mut parts = Vec::new();
    for (i, f) in formats.iter().enumerate() {
        if i + 1 == formats.len() {
            parts.push(f.label(f.number(v)));
        } else {
            let whole = v.trunc();
            if whole != 0.0 || !parts.is_empty() {
                parts.push(f.label(f.group(whole as u64)));
            }
            v = (v - whole) * formats[i + 1].factor;
        }
    }
    let s = parts.join(" ");
    if neg { format!("-{s}") } else { s }
}

/// A rectilinear measure dictionary.
#[derive(Debug, Clone, PartialEq)]
pub struct Measure {
    /// `/R`: the scale ratio as text ("1 in = 10 ft").
    pub ratio: String,
    pub x: Vec<NumberFormat>,
    /// Empty: as `x`.
    pub y: Vec<NumberFormat>,
    pub distance: Vec<NumberFormat>,
    pub area: Vec<NumberFormat>,
    /// `/O`: the origin of the measure coordinates, user space.
    pub origin: Point,
}

impl Measure {
    /// Millimetres (no viewport).
    pub fn millimetres() -> Self {
        let mm = NumberFormat::new("mm", 25.4 / 72.0, 2);
        Self {
            ratio: "1 pt = 0.3528 mm".into(),
            x: vec![mm.clone()],
            y: Vec::new(),
            distance: vec![NumberFormat::new("mm", 1.0, 2)],
            area: vec![NumberFormat::new("mm²", 1.0, 2)],
            origin: Point::ZERO,
        }
    }

    fn read(d: &Dict<'_>) -> Option<Self> {
        if d.get::<Name<'_>>(b"Subtype").is_some_and(|n| n.as_str() != "RL") {
            return None;
        }
        let formats = |k: &[u8]| -> Vec<NumberFormat> {
            d.get::<Array<'_>>(k).map(|a| a.iter::<Dict<'_>>().filter_map(|f| NumberFormat::read(&f)).collect()).unwrap_or_default()
        };
        let x = formats(b"X");
        if x.is_empty() {
            return None;
        }
        let ratio = match d.get::<Object<'_>>(b"R") {
            Some(Object::String(s)) => info::text(s.as_bytes()),
            _ => String::new(),
        };
        let mut distance = formats(b"D");
        if distance.is_empty() {
            distance = x.iter().cloned().enumerate().map(|(i, mut f)| {
                if i == 0 {
                    f.factor = 1.0;
                }
                f
            }).collect();
        }
        let mut area = formats(b"A");
        if area.is_empty() {
            let mut a = distance[0].clone();
            a.factor = 1.0;
            a.unit = format!("{}²", a.unit);
            area = vec![a];
        }
        let origin = d.get::<Array<'_>>(b"O").map(|a| {
            let v: Vec<f64> = a.iter::<f64>().collect();
            Point::new(v.first().copied().unwrap_or(0.0), v.get(1).copied().unwrap_or(0.0))
        });
        Some(Self { ratio, x, y: formats(b"Y"), distance, area, origin: origin.unwrap_or(Point::ZERO) })
    }

    fn cx(&self) -> f64 {
        self.x[0].factor
    }

    fn cy(&self) -> f64 {
        self.y.first().map_or(self.cx(), |f| f.factor)
    }
}

/// A viewport of a page (`/VP`).
#[derive(Debug, Clone, PartialEq)]
pub struct Viewport {
    /// `/BBox` in page space.
    pub bbox: Rect,
    pub name: Option<String>,
    pub measure: Option<Measure>,
}

/// A measured value.
#[derive(Debug, Clone, PartialEq)]
pub struct Measurement {
    /// In the measure's (first distance or area) unit.
    pub value: f64,
    pub unit: String,
    /// Formatted with the measure's number formats.
    pub text: String,
    /// The same in page space units (points, or points squared).
    pub page_value: f64,
}

/// Measuring at one place of a page: its viewport's measure (or
/// millimetres) and the page-to-user-space map.
#[derive(Debug, Clone)]
pub struct MeasureContext {
    pub measure: Measure,
    /// The viewport the measure came from.
    pub viewport: Option<Viewport>,
    to_user: Affine,
}

impl MeasureContext {
    /// A context for a page with no viewport.
    pub fn plain(page_transform: Affine) -> Self {
        Self { measure: Measure::millimetres(), viewport: None, to_user: page_transform.inverse() }
    }

    /// Whether the measure is calibrated (from a viewport).
    pub fn calibrated(&self) -> bool {
        self.viewport.as_ref().is_some_and(|v| v.measure.is_some())
    }

    /// Page point to measure coordinates in X (and Y) units.
    pub fn to_units(&self, p: Point) -> Point {
        let u = self.to_user * p;
        let o = self.measure.origin;
        Point::new((u.x - o.x) * self.measure.cx(), (u.y - o.y) * self.measure.cy())
    }

    fn dist_units(&self, a: Point, b: Point) -> f64 {
        (self.to_units(b) - self.to_units(a)).hypot()
    }

    fn distance_measurement(&self, x_units: f64, page: f64) -> Measurement {
        let f = &self.measure.distance;
        let value = x_units * f[0].factor;
        Measurement { value, unit: f[0].unit.clone(), text: format_value(f, value), page_value: page }
    }

    pub fn distance(&self, a: Point, b: Point) -> Measurement {
        self.distance_measurement(self.dist_units(a, b), (b - a).hypot())
    }

    /// The length of a polyline (closed: back to the first point).
    pub fn perimeter(&self, pts: &[Point], closed: bool) -> Measurement {
        let mut u = 0.0;
        let mut p = 0.0;
        let n = pts.len();
        let segs = if closed && n > 2 { n } else { n.saturating_sub(1) };
        for i in 0..segs {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            u += self.dist_units(a, b);
            p += (b - a).hypot();
        }
        self.distance_measurement(u, p)
    }

    /// The area of a polygon.
    pub fn area(&self, pts: &[Point]) -> Measurement {
        let units: Vec<Point> = pts.iter().map(|p| self.to_units(*p)).collect();
        let a = polygon_area(&units);
        let f = &self.measure.area;
        let value = a * f[0].factor;
        Measurement { value, unit: f[0].unit.clone(), text: format_value(f, value), page_value: polygon_area(pts) }
    }
}

/// The area of a simple polygon (shoelace), always positive.
pub fn polygon_area(pts: &[Point]) -> f64 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    let mut s = 0.0;
    for i in 0..n {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        s += a.x * b.y - b.x * a.y;
    }
    s.abs() / 2.0
}

/// The perimeter of a closed polygon.
pub fn polygon_perimeter(pts: &[Point]) -> f64 {
    let n = pts.len();
    if n < 2 {
        return 0.0;
    }
    (0..n).map(|i| (pts[(i + 1) % n] - pts[i]).hypot()).sum()
}

/// The angle between segments `a0-a1` and `b0-b1`, degrees 0..=180 (the
/// angle between their directions); `None` for a zero-length segment.
pub fn angle_between(a0: Point, a1: Point, b0: Point, b1: Point) -> Option<f64> {
    let (u, v) = (a1 - a0, b1 - b0);
    let (lu, lv) = (u.hypot(), v.hypot());
    if lu <= 0.0 || lv <= 0.0 {
        return None;
    }
    let c = (u.dot(v) / (lu * lv)).clamp(-1.0, 1.0);
    Some(c.acos().to_degrees())
}

/// The angle at `vertex` between the rays to `a` and `b`, degrees 0..=180.
pub fn angle_at(vertex: Point, a: Point, b: Point) -> Option<f64> {
    angle_between(vertex, a, vertex, b)
}

impl Document {
    /// The viewports of page `index` (`/VP`), in page space.
    pub fn viewports(&self, index: usize) -> Vec<Viewport> {
        let pages = self.pdf.pages();
        let Some(page) = pages.get(index) else { return Vec::new() };
        let t = crate::page_transform(page);
        let Some(vps) = page.raw().get::<Array<'_>>(b"VP") else { return Vec::new() };
        vps.iter::<Dict<'_>>()
            .filter_map(|vp| {
                let b: Vec<f64> = vp.get::<Array<'_>>(b"BBox")?.iter::<f64>().collect();
                if b.len() < 4 {
                    return None;
                }
                let r = Rect::new(b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3]));
                let name = match vp.get::<Object<'_>>(b"Name") {
                    Some(Object::String(s)) => Some(info::text(s.as_bytes())),
                    _ => None,
                };
                Some(Viewport { bbox: t.transform_rect_bbox(r), name, measure: vp.get::<Dict<'_>>(b"Measure").and_then(|m| Measure::read(&m)) })
            })
            .collect()
    }

    /// How to measure at page point `p` of page `index`: the last viewport
    /// containing it (ISO 32000 12.9.2), else millimetres.
    pub fn measure_at(&self, index: usize, p: Point) -> MeasureContext {
        let pages = self.pdf.pages();
        let t = pages.get(index).map_or(Affine::IDENTITY, |pg| crate::page_transform(pg));
        let mut ctx = MeasureContext::plain(t);
        if let Some(vp) = self.viewports(index).into_iter().rev().find(|v| v.bbox.contains(p)) {
            if let Some(m) = vp.measure.clone() {
                ctx.measure = m;
            }
            ctx.viewport = Some(vp);
        }
        ctx
    }

    /// The snap index of page `index` (from the recorded page geometry,
    /// cached in `cache` with it).
    pub fn snap_index(&self, index: usize, cache: &mut InspectCache) -> Result<Arc<SnapIndex>, SourceError> {
        if let Some(s) = cache.snaps.iter().find(|s| s.page == index) {
            return Ok(s.clone());
        }
        let objects = self.page_objects(index, cache)?;
        let boxes = self.page_boxes(index);
        let s = Arc::new(SnapIndex::build(&objects, boxes.as_ref()));
        if cache.snaps.len() >= 4 {
            cache.snaps.remove(0);
        }
        cache.snaps.push(s.clone());
        Ok(s)
    }
}

// ------------------------------------------------------------------ snapping

/// What a snap point is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapKind {
    Endpoint,
    Midpoint,
    Intersection,
    BoxCorner(BoxKind),
    BoxEdge(BoxKind),
    /// The nearest point of a straight path segment.
    OnPath,
}

impl SnapKind {
    /// Lower is preferred.
    fn rank(self) -> u8 {
        match self {
            SnapKind::Endpoint | SnapKind::Intersection | SnapKind::BoxCorner(_) => 0,
            SnapKind::Midpoint => 1,
            SnapKind::BoxEdge(_) | SnapKind::OnPath => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapPoint {
    pub point: Point,
    pub kind: SnapKind,
    /// From the query point, page units.
    pub distance: f64,
}

/// Straight segments and vertices kept at most per page.
pub const MAX_SNAP_SEGMENTS: usize = 400_000;
/// Segments looked at for intersections per query.
const MAX_INTERSECTION_SEGMENTS: usize = 64;
const GRID: usize = 64;

/// Snap candidates of one page in a uniform grid.
pub struct SnapIndex {
    pub page: usize,
    bounds: Rect,
    /// Straight segments.
    segments: Vec<(Point, Point)>,
    /// Vertices (path endpoints, curve ends).
    vertices: Vec<Point>,
    /// Per cell: indices of segments and of vertices.
    seg_cells: Vec<Vec<u32>>,
    vert_cells: Vec<Vec<u32>>,
    /// Segments too long for the grid (looked at for every query).
    long: Vec<u32>,
    boxes: Vec<(BoxKind, Rect)>,
    /// Geometry beyond the limits was left out.
    pub truncated: bool,
}

impl SnapIndex {
    pub(crate) fn build(objects: &PageObjects, boxes: Option<&PageBoxes>) -> Self {
        let mut segments = Vec::new();
        let mut vertices = Vec::new();
        let mut truncated = false;
        let mut bounds: Option<Rect> = None;
        for r in &objects.objects {
            let path = match &r.geom {
                Geom::Fill(p, _) | Geom::Stroke(p, _) => p,
                _ => continue,
            };
            if segments.len() + vertices.len() >= MAX_SNAP_SEGMENTS {
                truncated = true;
                break;
            }
            let mut start = Point::ZERO;
            let mut last = Point::ZERO;
            for el in path.elements() {
                match *el {
                    PathEl::MoveTo(p) => {
                        start = p;
                        last = p;
                        vertices.push(p);
                    }
                    PathEl::LineTo(p) => {
                        segments.push((last, p));
                        vertices.push(p);
                        last = p;
                    }
                    PathEl::QuadTo(_, p) | PathEl::CurveTo(_, _, p) => {
                        vertices.push(p);
                        last = p;
                    }
                    PathEl::ClosePath => {
                        if last != start {
                            segments.push((last, start));
                        }
                        last = start;
                    }
                }
            }
            let b = r.info.bbox;
            bounds = Some(bounds.map_or(b, |x| x.union(b)));
        }
        let box_list: Vec<(BoxKind, Rect)> = boxes.map(|b| BoxKind::ALL.iter().map(|k| (*k, b.get(*k).rect)).collect()).unwrap_or_default();
        let page = boxes.map(|b| Rect::new(0.0, 0.0, b.page.width, b.page.height));
        let bounds = match (bounds, page) {
            (Some(a), Some(b)) => a.union(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => Rect::new(0.0, 0.0, 1.0, 1.0),
        };
        let mut s = Self {
            page: objects.page,
            bounds,
            segments,
            vertices,
            seg_cells: vec![Vec::new(); GRID * GRID],
            vert_cells: vec![Vec::new(); GRID * GRID],
            long: Vec::new(),
            boxes: box_list,
            truncated,
        };
        for (i, v) in s.vertices.iter().enumerate() {
            if let Some(c) = s.cell(*v) {
                s.vert_cells[c].push(i as u32);
            }
        }
        for i in 0..s.segments.len() {
            let (a, b) = s.segments[i];
            let (c0, c1) = (s.cell_xy(a), s.cell_xy(b));
            let (x0, x1) = (c0.0.min(c1.0), c0.0.max(c1.0));
            let (y0, y1) = (c0.1.min(c1.1), c0.1.max(c1.1));
            if (x1 - x0 + 1) * (y1 - y0 + 1) > 64 {
                s.long.push(i as u32);
                continue;
            }
            for y in y0..=y1 {
                for x in x0..=x1 {
                    s.seg_cells[y * GRID + x].push(i as u32);
                }
            }
        }
        s
    }

    fn cell_xy(&self, p: Point) -> (usize, usize) {
        let w = self.bounds.width().max(1e-9);
        let h = self.bounds.height().max(1e-9);
        let x = (((p.x - self.bounds.x0) / w * GRID as f64).floor() as i64).clamp(0, GRID as i64 - 1) as usize;
        let y = (((p.y - self.bounds.y0) / h * GRID as f64).floor() as i64).clamp(0, GRID as i64 - 1) as usize;
        (x, y)
    }

    fn cell(&self, p: Point) -> Option<usize> {
        let (x, y) = self.cell_xy(p);
        Some(y * GRID + x)
    }

    /// Cells within `tol` of `p`.
    fn cells_near(&self, p: Point, tol: f64) -> Vec<usize> {
        let (x0, y0) = self.cell_xy(Point::new(p.x - tol, p.y - tol));
        let (x1, y1) = self.cell_xy(Point::new(p.x + tol, p.y + tol));
        let mut out = Vec::new();
        for y in y0..=y1 {
            for x in x0..=x1 {
                out.push(y * GRID + x);
            }
        }
        out
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    /// Every snap candidate within `tolerance` page units of `p`, best
    /// first (endpoints, intersections and box corners before midpoints,
    /// before edges; nearer first).
    pub fn candidates(&self, p: Point, tolerance: f64) -> Vec<SnapPoint> {
        let tol = if tolerance.is_finite() { tolerance.max(0.0) } else { 0.0 };
        let mut out = Vec::new();
        let mut add = |q: Point, kind: SnapKind| {
            let d = (q - p).hypot();
            if d <= tol {
                out.push(SnapPoint { point: q, kind, distance: d });
            }
        };
        let cells = self.cells_near(p, tol);
        let mut segs: Vec<u32> = Vec::new();
        for c in &cells {
            for &v in &self.vert_cells[*c] {
                add(self.vertices[v as usize], SnapKind::Endpoint);
            }
            segs.extend_from_slice(&self.seg_cells[*c]);
        }
        segs.extend(self.long.iter().copied().filter(|&i| {
            let (a, b) = self.segments[i as usize];
            super::inspect::seg_distance(a, b, p) <= tol
        }));
        segs.sort_unstable();
        segs.dedup();
        let near: Vec<(Point, Point)> =
            segs.iter().map(|&i| self.segments[i as usize]).filter(|(a, b)| super::inspect::seg_distance(*a, *b, p) <= tol).collect();
        for &(a, b) in &near {
            add(a.midpoint(b), SnapKind::Midpoint);
            add(nearest_on(a, b, p), SnapKind::OnPath);
        }
        // Intersections of the segments near the point (bounded).
        let k = near.len().min(MAX_INTERSECTION_SEGMENTS);
        for i in 0..k {
            for j in i + 1..k {
                if let Some(q) = intersect(near[i], near[j]) {
                    add(q, SnapKind::Intersection);
                }
            }
        }
        for (kind, r) in &self.boxes {
            for c in [Point::new(r.x0, r.y0), Point::new(r.x1, r.y0), Point::new(r.x1, r.y1), Point::new(r.x0, r.y1)] {
                add(c, SnapKind::BoxCorner(*kind));
            }
            let edges = [
                (Point::new(r.x0, r.y0), Point::new(r.x1, r.y0)),
                (Point::new(r.x1, r.y0), Point::new(r.x1, r.y1)),
                (Point::new(r.x1, r.y1), Point::new(r.x0, r.y1)),
                (Point::new(r.x0, r.y1), Point::new(r.x0, r.y0)),
            ];
            for (a, b) in edges {
                add(nearest_on(a, b, p), SnapKind::BoxEdge(*kind));
            }
        }
        out.sort_by(|a, b| a.kind.rank().cmp(&b.kind.rank()).then(a.distance.partial_cmp(&b.distance).unwrap_or(std::cmp::Ordering::Equal)));
        // Equal points of the same kind once.
        out.dedup_by(|a, b| a.kind == b.kind && (a.point - b.point).hypot() < 1e-9);
        out
    }

    /// The best snap point within `tolerance`, if any.
    pub fn snap(&self, p: Point, tolerance: f64) -> Option<SnapPoint> {
        self.candidates(p, tolerance).into_iter().next()
    }
}

fn nearest_on(a: Point, b: Point, p: Point) -> Point {
    let d = b - a;
    let len2 = d.hypot2();
    if len2 <= 0.0 {
        return a;
    }
    a + d * ((p - a).dot(d) / len2).clamp(0.0, 1.0)
}

/// The intersection point of two segments (not of parallel ones).
fn intersect((a, b): (Point, Point), (c, d): (Point, Point)) -> Option<Point> {
    let r = b - a;
    let s = d - c;
    let den = r.cross(s);
    if den.abs() < 1e-12 {
        return None;
    }
    let t = (c - a).cross(s) / den;
    let u = (c - a).cross(r) / den;
    const E: f64 = 1e-9;
    ((-E..=1.0 + E).contains(&t) && (-E..=1.0 + E).contains(&u)).then(|| a + r * t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prepress::tests::{raw_pdf, stream};
    use std::sync::Arc;

    #[test]
    fn number_formats() {
        let mm = NumberFormat::new("mm", 1.0, 2);
        assert_eq!(format_value(&[mm.clone()], 12.345), "12.35 mm");
        assert_eq!(format_value(&[mm.clone()], 12.0), "12 mm");
        assert_eq!(format_value(&[mm], 1234567.5), "1,234,567.5 mm");
        // Feet and inches, inches in sixteenths.
        let ft = NumberFormat::new("ft", 1.0, 0);
        let inch = NumberFormat { fraction: FractionStyle::Fraction, precision: 16, ..NumberFormat::new("in", 12.0, 0) };
        assert_eq!(format_value(&[ft.clone(), inch.clone()], 10.5), "10 ft 6 in");
        assert_eq!(format_value(&[ft, inch], 2.0 + 3.5 / 12.0), "2 ft 3 1/2 in");
        let r = NumberFormat { fraction: FractionStyle::Round, label_first: true, ..NumberFormat::new("$", 1.0, 0) };
        assert_eq!(format_value(&[r], 2.6), "$ 3");
    }

    #[test]
    fn geometry() {
        let sq = [Point::new(0.0, 0.0), Point::new(10.0, 0.0), Point::new(10.0, 10.0), Point::new(0.0, 10.0)];
        assert_eq!(polygon_area(&sq), 100.0);
        assert_eq!(polygon_perimeter(&sq), 40.0);
        let a = angle_between(Point::ZERO, Point::new(1.0, 0.0), Point::ZERO, Point::new(0.0, 2.0)).unwrap();
        assert!((a - 90.0).abs() < 1e-9);
        let a = angle_at(Point::ZERO, Point::new(1.0, 0.0), Point::new(1.0, 1.0)).unwrap();
        assert!((a - 45.0).abs() < 1e-9);
        assert!(angle_between(Point::ZERO, Point::ZERO, Point::ZERO, Point::new(1.0, 0.0)).is_none());
    }

    /// A page with a viewport whose measure says 1 pt = 2 m (and the
    /// area in m²), and a drawing of two crossing lines.
    fn doc() -> Arc<Document> {
        let vp = "/VP [<< /Type /Viewport /BBox [0 0 100 100] /Name (Plan) /Measure << /Type /Measure /Subtype /RL /R (1 pt = 2 m) \
            /X [<< /U (m) /C 2 /D 100 >>] /D [<< /U (m) /C 1 /D 100 >>] /A [<< /U (m\\262) /C 1 /D 10 >>] >> >>]";
        let objs = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /TrimBox [10 10 190 90] {vp} /Contents 4 0 R >>").into_bytes(),
            stream("", b"1 w 20 20 m 80 80 l S 20 80 m 80 20 l S 120 20 m 180 20 l 180 60 l h S"),
        ];
        Document::from_bytes(Arc::new(raw_pdf(&objs))).unwrap()
    }

    #[test]
    fn calibrated_distances_and_areas() {
        let d = doc();
        let vps = d.viewports(0);
        assert_eq!(vps.len(), 1);
        assert_eq!(vps[0].name.as_deref(), Some("Plan"));
        // Inside the viewport: 1 pt = 2 m.
        let c = d.measure_at(0, Point::new(50.0, 50.0));
        assert!(c.calibrated());
        assert_eq!(c.measure.ratio, "1 pt = 2 m");
        let m = c.distance(Point::new(10.0, 10.0), Point::new(13.0, 14.0));
        assert!((m.value - 10.0).abs() < 1e-9 && m.unit == "m" && m.text == "10 m" && (m.page_value - 5.0).abs() < 1e-9, "{m:?}");
        let sq = [Point::new(0.0, 0.0), Point::new(10.0, 0.0), Point::new(10.0, 10.0), Point::new(0.0, 10.0)];
        let a = c.area(&sq);
        assert!((a.value - 400.0).abs() < 1e-6, "{a:?}");
        assert_eq!(a.text, "400 m\u{b2}");
        let p = c.perimeter(&sq, true);
        assert!((p.value - 80.0).abs() < 1e-9);
        // Outside it: millimetres.
        let c = d.measure_at(0, Point::new(150.0, 50.0));
        assert!(!c.calibrated());
        let m = c.distance(Point::new(0.0, 0.0), Point::new(72.0, 0.0));
        assert!((m.value - 25.4).abs() < 1e-9 && m.text == "25.4 mm", "{m:?}");
    }

    #[test]
    fn snapping_to_geometry_and_boxes() {
        let d = doc();
        let mut cache = InspectCache::new();
        let s = d.snap_index(0, &mut cache).unwrap();
        assert!(s.segment_count() >= 5);
        // Page space: y down from the top (100 high): (x, 100 - y).
        let pt = |x: f64, y: f64| Point::new(x, 100.0 - y);
        // The crossing of the two diagonals at (50, 50).
        let c = s.snap(pt(51.0, 49.5), 3.0).unwrap();
        assert_eq!(c.kind, SnapKind::Intersection, "{c:?}");
        assert!((c.point - pt(50.0, 50.0)).hypot() < 1e-6);
        // An endpoint.
        let e = s.snap(pt(21.0, 21.0), 3.0).unwrap();
        assert_eq!(e.kind, SnapKind::Endpoint);
        assert!((e.point - pt(20.0, 20.0)).hypot() < 1e-9);
        // The midpoint of the bottom segment of the triangle.
        let m = s.snap(pt(150.5, 21.0), 2.0).unwrap();
        assert_eq!(m.kind, SnapKind::Midpoint, "{m:?}");
        // The closing segment of the triangle counts too.
        assert!(s.candidates(pt(150.0, 40.0), 1.0).iter().any(|c| c.kind == SnapKind::OnPath));
        // A trim box corner.
        let t = s.snap(pt(11.0, 89.0), 2.0).unwrap();
        assert_eq!(t.kind, SnapKind::BoxCorner(BoxKind::Trim));
        // A trim box edge.
        let e = s.snap(pt(100.0, 89.0), 2.0).unwrap();
        assert_eq!(e.kind, SnapKind::BoxEdge(BoxKind::Trim));
        assert!((e.point.y - pt(0.0, 90.0).y).abs() < 1e-9);
        // Nothing far away; cached.
        assert!(s.snap(pt(100.0, 50.0), 1.0).is_none());
        assert!(Arc::ptr_eq(&s, &d.snap_index(0, &mut cache).unwrap()));
    }
}
