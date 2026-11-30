//! pdfrust: appearances made up for annotations that have no `/AP /N`
//! (12.5.6): the common markup types are drawn from their geometry, border
//! and colours, the way other viewers do. The appearance is written as a
//! small content stream and interpreted like an appearance stream (without
//! resources, so a page's `/Default*` spaces do not apply to it). Text
//! (FreeText, stamps, icons, form fields) is laid out here and drawn with a
//! Unicode font from the font resolver (`FontCache::unicode_font`), whose
//! missing glyphs come from the per-glyph fallback.

use super::interpret_dyn;
use super::state::TextStateFont;
use crate::BlendMode;
use crate::context::Context;
use crate::device::Device;
use crate::font::{FallbackFontQuery, Font, FontQuery, StandardFont, UNITS_PER_EM};
use crate::util::RectExt;
use hayro_syntax::content::TypedIter;
use hayro_syntax::object::{Array, Dict, Name, Object, Rect};
use hayro_syntax::page::Resources;
use hayro_syntax::xref::XRef;
use kurbo::{Affine, Point, Vec2};
use std::fmt::Write;

/// The subtypes of ISO 32000-2 (an `Invisible` annotation of another
/// subtype is not drawn).
pub(crate) fn is_standard_subtype(subtype: &str) -> bool {
    matches!(
        subtype,
        "Text"
            | "Link"
            | "FreeText"
            | "Line"
            | "Square"
            | "Circle"
            | "Polygon"
            | "PolyLine"
            | "Highlight"
            | "Underline"
            | "Squiggly"
            | "StrikeOut"
            | "Caret"
            | "Stamp"
            | "Ink"
            | "Popup"
            | "FileAttachment"
            | "Sound"
            | "Movie"
            | "Screen"
            | "Widget"
            | "PrinterMark"
            | "TrapNet"
            | "Watermark"
            | "3D"
            | "Redact"
            | "Projection"
            | "RichMedia"
    )
}

/// A made-up appearance, in default user space.
pub(crate) struct Synthesized {
    /// Content stream operators (no resources needed).
    content: String,
    /// `/CA`.
    opacity: f32,
    blend_mode: BlendMode,
    /// Text drawn over the content.
    texts: Vec<TextBlock>,
}

/// `/C` or `/IC`.
enum AnnotColor {
    /// Not given.
    Missing,
    /// Given as an empty array (or invalid): transparent.
    Transparent,
    /// Operators to set it as fill and as stroke colour.
    Ops { fill: String, stroke: String },
}

impl AnnotColor {
    fn read(annot: &Dict<'_>, key: &[u8]) -> Self {
        let Some(arr) = annot.get::<Array<'_>>(key) else {
            return Self::Missing;
        };
        let v: Vec<f32> = arr.iter::<f32>().filter(|v| v.is_finite()).collect();
        let list = |v: &[f32]| v.iter().map(|c| num(c.clamp(0.0, 1.0) as f64)).collect::<Vec<_>>().join(" ");
        match v.len() {
            1 => Self::Ops { fill: format!("{} g", list(&v)), stroke: format!("{} G", list(&v)) },
            3 => Self::Ops { fill: format!("{} rg", list(&v)), stroke: format!("{} RG", list(&v)) },
            4 => Self::Ops { fill: format!("{} k", list(&v)), stroke: format!("{} K", list(&v)) },
            _ => Self::Transparent,
        }
    }

    /// The colour, or `default` (a list of gray / RGB components) when it is
    /// missing; `None` when transparent.
    fn or(self, default: &[f32]) -> Option<(String, String)> {
        match self {
            Self::Ops { fill, stroke } => Some((fill, stroke)),
            Self::Transparent => None,
            Self::Missing => {
                let l = default.iter().map(|c| num(*c as f64)).collect::<Vec<_>>().join(" ");
                Some(if default.len() == 3 {
                    (format!("{l} rg"), format!("{l} RG"))
                } else {
                    (format!("{l} g"), format!("{l} G"))
                })
            }
        }
    }

    fn given(self) -> Option<(String, String)> {
        match self {
            Self::Ops { fill, stroke } => Some((fill, stroke)),
            _ => None,
        }
    }
}

/// `/BS` or `/Border`.
struct Border {
    width: f64,
    dash: Option<Vec<f64>>,
    underline: bool,
    /// `/BS` or `/Border` is present.
    explicit: bool,
}

impl Border {
    fn read(annot: &Dict<'_>) -> Self {
        if let Some(bs) = annot.get::<Dict<'_>>(b"BS") {
            let style = bs.get::<Name<'_>>(b"S");
            let style = style.as_deref().unwrap_or(b"S".as_slice());
            let dash = (style == b"D").then(|| {
                bs.get::<Array<'_>>(b"D")
                    .map(|a| a.iter::<f32>().map(|v| v as f64).collect::<Vec<_>>())
                    .filter(|d| !d.is_empty() && d.iter().all(|v| v.is_finite() && *v >= 0.0) && d.iter().any(|v| *v > 0.0))
                    .unwrap_or_else(|| vec![3.0])
            });
            return Self {
                width: bs.get::<f32>(b"W").map(|w| w as f64).unwrap_or(1.0),
                dash,
                underline: style == b"U",
                explicit: true,
            };
        }
        if let Some(arr) = annot.get::<Array<'_>>(b"Border") {
            let mut numbers = Vec::new();
            let mut dash = None;
            for o in arr.iter::<Object<'_>>() {
                match o {
                    Object::Number(n) => numbers.push(n.as_f64()),
                    Object::Array(a) => {
                        let d: Vec<f64> = a.iter::<f32>().map(|v| v as f64).collect();
                        if d.iter().all(|v| v.is_finite() && *v >= 0.0) && d.iter().any(|v| *v > 0.0) {
                            dash = Some(d);
                        }
                    }
                    _ => {}
                }
            }
            return Self {
                width: numbers.get(2).copied().unwrap_or(1.0),
                dash,
                underline: false,
                explicit: true,
            };
        }
        Self { width: 1.0, dash: None, underline: false, explicit: false }
    }

    fn width(&self) -> f64 {
        if self.width.is_finite() { self.width.max(0.0) } else { 0.0 }
    }

    /// `w` and `d` operators.
    fn ops(&self) -> String {
        let mut s = format!("{} w", num(self.width()));
        if let Some(d) = &self.dash {
            let list = d.iter().map(|v| num(*v)).collect::<Vec<_>>().join(" ");
            let _ = write!(s, " [{list}] 0 d");
        }
        s
    }
}

/// A number for a content stream.
fn num(v: f64) -> String {
    if !v.is_finite() {
        return "0".into();
    }
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" || s == "-0" { "0".into() } else { s.into() }
}

fn pt(p: Point) -> String {
    format!("{} {}", num(p.x), num(p.y))
}

fn numbers(annot: &Dict<'_>, key: &[u8]) -> Vec<f64> {
    annot
        .get::<Array<'_>>(key)
        .map(|a| a.iter::<f32>().map(|v| v as f64).filter(|v| v.is_finite()).collect())
        .unwrap_or_default()
}

fn points(values: &[f64]) -> Vec<Point> {
    values.chunks_exact(2).map(|c| Point::new(c[0], c[1])).collect()
}

/// A polyline: `m` and `l` operators.
fn polyline(points: &[Point]) -> String {
    let mut s = String::new();
    for (i, p) in points.iter().enumerate() {
        let _ = write!(s, "{} {} ", pt(*p), if i == 0 { "m" } else { "l" });
    }
    s
}

/// The quadrilaterals of `/QuadPoints`, each as the conventional
/// `[upper left, upper right, lower left, lower right]` (the order nearly
/// every producer writes and other viewers assume).
fn quads(annot: &Dict<'_>) -> Vec<[Point; 4]> {
    points(&numbers(annot, b"QuadPoints"))
        .chunks_exact(4)
        .map(|q| [q[0], q[1], q[2], q[3]])
        .collect()
}

/// The quadrilateral's corners in order around its centre (so that any
/// order in the file gives a simple polygon).
fn quad_outline(q: &[Point; 4]) -> [Point; 4] {
    let c = Point::new(
        q.iter().map(|p| p.x).sum::<f64>() / 4.0,
        q.iter().map(|p| p.y).sum::<f64>() / 4.0,
    );
    let mut sorted = *q;
    sorted.sort_by(|a, b| {
        let aa = (a.y - c.y).atan2(a.x - c.x);
        let ab = (b.y - c.y).atan2(b.x - c.x);
        aa.total_cmp(&ab)
    });
    sorted
}

/// An ellipse inscribed in `r`: `m` and `c` operators.
fn ellipse(r: kurbo::Rect) -> String {
    const K: f64 = 0.552_284_75;
    let (cx, cy) = (r.center().x, r.center().y);
    let (rx, ry) = (r.width() / 2.0, r.height() / 2.0);
    let (ox, oy) = (rx * K, ry * K);
    let p = |x: f64, y: f64| pt(Point::new(x, y));
    format!(
        "{} m {} {} {} c {} {} {} c {} {} {} c {} {} {} c h ",
        p(cx + rx, cy),
        p(cx + rx, cy + oy),
        p(cx + ox, cy + ry),
        p(cx, cy + ry),
        p(cx - ox, cy + ry),
        p(cx - rx, cy + oy),
        p(cx - rx, cy),
        p(cx - rx, cy - oy),
        p(cx - ox, cy - ry),
        p(cx, cy - ry),
        p(cx + ox, cy - ry),
        p(cx + rx, cy - oy),
        p(cx + rx, cy),
    )
}

/// Painting operator for a closed shape with an optional fill and stroke.
fn paint_op(fill: bool, stroke: bool) -> Option<&'static str> {
    match (fill, stroke) {
        (true, true) => Some("B"),
        (true, false) => Some("f"),
        (false, true) => Some("S"),
        (false, false) => None,
    }
}

/// The rectangle inside `/RD` (rectangle differences: left, top, right,
/// bottom), or `rect` itself.
fn inner_rect(annot: &Dict<'_>, rect: kurbo::Rect) -> kurbo::Rect {
    let rd = numbers(annot, b"RD");
    if rd.len() == 4 && rd.iter().all(|v| *v >= 0.0) {
        let r = kurbo::Rect::new(rect.x0 + rd[0], rect.y0 + rd[3], rect.x1 - rd[2], rect.y1 - rd[1]);
        if r.width() > 0.0 && r.height() > 0.0 {
            return r;
        }
    }
    rect
}

/// `rect` shrunk by `d` on every side.
fn shrink(rect: kurbo::Rect, d: f64) -> kurbo::Rect {
    rect.inset(-d)
}

fn re(r: kurbo::Rect) -> String {
    format!("{} {} {} {} re ", num(r.x0), num(r.y0), num(r.width()), num(r.height()))
}

fn rotate(v: Vec2, angle: f64) -> Vec2 {
    let (s, c) = angle.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

/// A circular arc as `c` operators (with an `m` to its start if `move_to`).
fn arc_ops(center: Point, r: f64, start: f64, sweep: f64, move_to: bool) -> String {
    let mut s = String::new();
    let p0 = center + Vec2::new(r * start.cos(), r * start.sin());
    let _ = write!(s, "{} {} ", pt(p0), if move_to { "m" } else { "l" });
    let arc = kurbo::Arc::new(center, Vec2::new(r, r), start, sweep, 0.0);
    arc.to_cubic_beziers(0.1, |a, b, c| {
        let _ = write!(s, "{} {} {} c ", pt(a), pt(b), pt(c));
    });
    s
}

/// A closed polygon: `m`, `l` and `h`.
fn polygon(points: &[Point]) -> String {
    format!("{}h ", polyline(points))
}

/// A rounded rectangle path.
fn rounded_rect(r: kurbo::Rect, radius: f64) -> String {
    let rr = radius.min(r.width() / 2.0).min(r.height() / 2.0).max(0.0);
    use std::f64::consts::{FRAC_PI_2, PI};
    let mut s = format!("{} m ", pt(Point::new(r.x0 + rr, r.y0)));
    let _ = write!(s, "{} l ", pt(Point::new(r.x1 - rr, r.y0)));
    s.push_str(&arc_ops(Point::new(r.x1 - rr, r.y0 + rr), rr, -FRAC_PI_2, FRAC_PI_2, false));
    let _ = write!(s, "{} l ", pt(Point::new(r.x1, r.y1 - rr)));
    s.push_str(&arc_ops(Point::new(r.x1 - rr, r.y1 - rr), rr, 0.0, FRAC_PI_2, false));
    let _ = write!(s, "{} l ", pt(Point::new(r.x0 + rr, r.y1)));
    s.push_str(&arc_ops(Point::new(r.x0 + rr, r.y1 - rr), rr, FRAC_PI_2, FRAC_PI_2, false));
    let _ = write!(s, "{} l ", pt(Point::new(r.x0, r.y0 + rr)));
    s.push_str(&arc_ops(Point::new(r.x0 + rr, r.y0 + rr), rr, PI, FRAC_PI_2, false));
    s.push_str("h ");
    s
}

/// The points of an ellipse inscribed in `r`, counter-clockwise.
fn ellipse_points(r: kurbo::Rect, n: usize) -> Vec<Point> {
    let c = r.center();
    (0..n)
        .map(|i| {
            let t = i as f64 / n as f64 * std::f64::consts::TAU;
            Point::new(c.x + r.width() / 2.0 * t.cos(), c.y + r.height() / 2.0 * t.sin())
        })
        .collect()
}

/// `/BE << /S /C /I i >>`: the bump radius of a cloudy border.
fn cloudy(annot: &Dict<'_>) -> Option<f64> {
    let be = annot.get::<Dict<'_>>(b"BE")?;
    if be.get::<Name<'_>>(b"S").as_deref() != Some(b"C".as_slice()) {
        return None;
    }
    let i = be.get::<f32>(b"I").filter(|v| v.is_finite()).unwrap_or(0.0).clamp(0.0, 2.0) as f64;
    Some(2.0 * (i + 1.0))
}

/// A cloudy outline around the closed polygon `poly`: semicircular bumps
/// of radius about `r` facing outwards (12.5.4, border effects).
fn cloud(poly: &[Point], r: f64) -> String {
    if poly.len() < 3 || r <= 0.0 {
        return polygon(poly);
    }
    let n = poly.len();
    let edges: Vec<(Point, Point)> = (0..n).map(|i| (poly[i], poly[(i + 1) % n])).collect();
    let perimeter: f64 = edges.iter().map(|(a, b)| (*b - *a).hypot()).sum();
    if perimeter <= 0.0 {
        return String::new();
    }
    // Twice the signed area: positive for counter-clockwise polygons.
    let area: f64 = edges.iter().map(|(a, b)| a.x * b.y - b.x * a.y).sum();
    let ccw = area >= 0.0;
    let bumps = ((perimeter / (2.0 * r * 0.85)).ceil() as usize).clamp(3, 2000);
    let step = perimeter / bumps as f64;
    // Points at equal distances along the outline.
    let mut points = Vec::with_capacity(bumps);
    let (mut edge, mut along) = (0, 0.0);
    for k in 0..bumps {
        let target = k as f64 * step;
        while edge < n - 1 && along + (edges[edge].1 - edges[edge].0).hypot() < target {
            along += (edges[edge].1 - edges[edge].0).hypot();
            edge += 1;
        }
        let (a, b) = edges[edge];
        let len = (b - a).hypot();
        let t = if len > 0.0 { ((target - along) / len).clamp(0.0, 1.0) } else { 0.0 };
        points.push(a.lerp(b, t));
    }
    let mut s = String::new();
    for k in 0..bumps {
        let (a, b) = (points[k], points[(k + 1) % bumps]);
        let m = a.midpoint(b);
        let chord = b - a;
        let radius = chord.hypot() / 2.0;
        if radius <= 0.0 {
            continue;
        }
        let outward = if ccw { Vec2::new(chord.y, -chord.x) } else { Vec2::new(-chord.y, chord.x) };
        let start = (a - m).atan2();
        // Sweeping +pi passes through `m + rotate(a - m, pi/2)`.
        let mid_ccw = rotate(a - m, std::f64::consts::FRAC_PI_2);
        let sweep = if mid_ccw.dot(outward) >= 0.0 { std::f64::consts::PI } else { -std::f64::consts::PI };
        s.push_str(&arc_ops(m, radius, start, sweep, k == 0));
    }
    s.push_str("h ");
    s
}

/// The two names of `/LE` (`None` for a missing entry).
fn line_endings(annot: &Dict<'_>) -> [String; 2] {
    let mut out = [String::from("None"), String::from("None")];
    match annot.get::<Object<'_>>(b"LE") {
        Some(Object::Array(a)) => {
            for (i, n) in a.iter::<Name<'_>>().take(2).enumerate() {
                out[i] = n.as_str().to_string();
            }
        }
        Some(Object::Name(n)) => out[0] = n.as_str().to_string(),
        _ => {}
    }
    out
}

/// A line ending (12.5.6.7, Table 179) at `tip`; `dir` points away from
/// the line. Painted with the current stroke colour; closed shapes are
/// filled with `fill` (`/IC`) when given.
fn line_ending(style: &str, tip: Point, dir: Vec2, width: f64, fill: Option<&str>) -> String {
    let len = dir.hypot();
    if len <= 0.0 {
        return String::new();
    }
    let d = dir / len;
    let n = Vec2::new(-d.y, d.x);
    let u = width.max(1.0);
    let half = 3.0 * u;
    let wing = 9.0 * u;
    let a30 = std::f64::consts::PI / 6.0;
    let closed = |path: String| match fill {
        Some(f) => format!("{f} {path}b "),
        None => format!("{path}s "),
    };
    let wings = |back: f64| {
        let w1 = tip + rotate(d * back, a30) * wing;
        let w2 = tip + rotate(d * back, -a30) * wing;
        (w1, w2)
    };
    match style {
        "Square" => {
            let pts = [tip + (d + n) * half, tip + (n - d) * half, tip - (d + n) * half, tip + (d - n) * half];
            closed(polyline(&pts))
        }
        "Circle" => closed(ellipse(kurbo::Rect::new(tip.x - half, tip.y - half, tip.x + half, tip.y + half))),
        "Diamond" => closed(polyline(&[tip + d * half, tip + n * half, tip - d * half, tip - n * half])),
        "OpenArrow" => {
            let (w1, w2) = wings(-1.0);
            format!("{}S ", polyline(&[w1, tip, w2]))
        }
        "ClosedArrow" => {
            let (w1, w2) = wings(-1.0);
            closed(polyline(&[w1, tip, w2]))
        }
        "ROpenArrow" => {
            let (w1, w2) = wings(1.0);
            format!("{}S ", polyline(&[w1, tip, w2]))
        }
        "RClosedArrow" => {
            let (w1, w2) = wings(1.0);
            closed(polyline(&[w1, tip, w2]))
        }
        "Butt" => format!("{}S ", polyline(&[tip + n * half, tip - n * half])),
        "Slash" => {
            let v = rotate(n, -a30);
            format!("{}S ", polyline(&[tip + v * half, tip - v * half]))
        }
        _ => String::new(),
    }
}

/// Both line endings of an open path through `pts`.
fn endings(annot: &Dict<'_>, pts: &[Point], width: f64, fill: Option<&str>) -> String {
    if pts.len() < 2 {
        return String::new();
    }
    let [start, end] = line_endings(annot);
    let last = pts.len() - 1;
    let mut s = String::from("[] 0 d 0 j ");
    s.push_str(&line_ending(&start, pts[0], pts[0] - pts[1], width, fill));
    s.push_str(&line_ending(&end, pts[last], pts[last] - pts[last - 1], width, fill));
    if s.len() == "[] 0 d 0 j ".len() { String::new() } else { s }
}

/// Make up an appearance for an annotation without `/AP /N`, for the
/// subtypes other viewers draw without one. `None` for other subtypes
/// (`Popup`, ...), for widgets unless the form has `/NeedAppearances
/// true`, and when there is nothing to draw.
pub(crate) fn synthesize(annot: &Dict<'_>, subtype: &str, xref: &XRef) -> Option<Synthesized> {
    let rect = annot.get::<Rect>(b"Rect").map(|r| r.to_kurbo().abs());
    let opacity = annot.get::<f32>(b"CA").filter(|a| a.is_finite()).unwrap_or(1.0).clamp(0.0, 1.0);
    let mut blend_mode = BlendMode::Normal;
    let mut texts = Vec::new();
    let mut s = String::new();

    match subtype {
        "Highlight" => {
            let (fill, _) = AnnotColor::read(annot, b"C").or(&[1.0, 1.0, 0.0])?;
            let quads = quads(annot);
            if quads.is_empty() {
                return None;
            }
            // Like a highlighter pen: the text below stays readable.
            blend_mode = BlendMode::Multiply;
            let _ = write!(s, "{fill} ");
            for q in &quads {
                let o = quad_outline(q);
                let _ = write!(s, "{}h ", polyline(&o));
            }
            s.push('f');
        }
        "Underline" | "StrikeOut" | "Squiggly" => {
            let (_, stroke) = AnnotColor::read(annot, b"C").or(&[0.0])?;
            let quads = quads(annot);
            if quads.is_empty() {
                return None;
            }
            let _ = write!(s, "{stroke} ");
            for [ul, ur, ll, lr] in &quads {
                // Height of the quad: from the lower to the upper edge.
                let up = ((ul.to_vec2() + ur.to_vec2()) - (ll.to_vec2() + lr.to_vec2())) / 2.0;
                let h = up.hypot();
                if h <= 0.0 {
                    continue;
                }
                let width = (h / 14.0).max(0.5);
                let along = |t: f64| (ll.lerp(*ul, t), lr.lerp(*ur, t));
                match subtype {
                    "Underline" => {
                        let (a, b) = along(width / h);
                        let _ = write!(s, "{} w {} m {} l S ", num(width), pt(a), pt(b));
                    }
                    "StrikeOut" => {
                        let (a, b) = along(0.5);
                        let _ = write!(s, "{} w {} m {} l S ", num(width), pt(a), pt(b));
                    }
                    _ => {
                        // A zigzag along the bottom.
                        let (a, b) = along(width / h);
                        let (a2, b2) = along(width / h + 0.12);
                        let len = (b - a).hypot();
                        let step = (h / 6.0).max(1.0);
                        let n = ((len / step).ceil() as usize).clamp(1, 10_000);
                        let _ = write!(s, "{} w 1 j ", num(width));
                        for i in 0..=n {
                            let t = i as f64 / n as f64;
                            let p = if i % 2 == 0 { a.lerp(b, t) } else { a2.lerp(b2, t) };
                            let _ = write!(s, "{} {} ", pt(p), if i == 0 { "m" } else { "l" });
                        }
                        s.push_str("S ");
                    }
                }
            }
        }
        "Square" | "Circle" => {
            let rect = rect?;
            let border = Border::read(annot);
            let stroke = AnnotColor::read(annot, b"C").or(&[0.0]).filter(|_| border.width() > 0.0);
            let fill = AnnotColor::read(annot, b"IC").given();
            let op = paint_op(fill.is_some(), stroke.is_some())?;
            let half = border.width() / 2.0;
            let cloud_r = cloudy(annot);
            // The cloud's bumps stay inside the rectangle (or `/RD` says
            // where the shape is).
            let has_rd = numbers(annot, b"RD").len() == 4;
            let r = match (cloud_r, has_rd) {
                (_, true) => inner_rect(annot, rect),
                (Some(cr), false) => shrink(rect, cr + half),
                (None, false) => shrink(rect, half),
            };
            if r.width() <= 0.0 || r.height() <= 0.0 {
                return None;
            }
            if let Some((f, _)) = &fill {
                let _ = write!(s, "{f} ");
            }
            if let Some((_, st)) = &stroke {
                let _ = write!(s, "{st} {} ", border.ops());
            }
            match (cloud_r, subtype) {
                (Some(cr), "Square") => {
                    s.push_str("1 j ");
                    s.push_str(&cloud(&[Point::new(r.x0, r.y0), Point::new(r.x1, r.y0), Point::new(r.x1, r.y1), Point::new(r.x0, r.y1)], cr));
                }
                (Some(cr), _) => {
                    s.push_str("1 j ");
                    s.push_str(&cloud(&ellipse_points(r, 96), cr));
                }
                (None, "Square") => s.push_str(&re(r)),
                (None, _) => s.push_str(&ellipse(r)),
            }
            s.push_str(op);
        }
        "Line" => {
            let l = points(&numbers(annot, b"L"));
            if l.len() < 2 {
                return None;
            }
            let border = Border::read(annot);
            let (_, stroke) = AnnotColor::read(annot, b"C").or(&[0.0]).filter(|_| border.width() > 0.0)?;
            let fill = AnnotColor::read(annot, b"IC").given().map(|(f, _)| f);
            let _ = write!(s, "{stroke} {} {}S ", border.ops(), polyline(&l[..2]));
            s.push_str(&endings(annot, &l[..2], border.width(), fill.as_deref()));
        }
        "PolyLine" | "Polygon" => {
            let v = points(&numbers(annot, b"Vertices"));
            if v.len() < 2 {
                return None;
            }
            let border = Border::read(annot);
            let stroke = AnnotColor::read(annot, b"C").or(&[0.0]).filter(|_| border.width() > 0.0);
            let closed = subtype == "Polygon";
            let fill = AnnotColor::read(annot, b"IC").given();
            let op = paint_op(closed && fill.is_some(), stroke.is_some())?;
            if let Some((f, _)) = &fill {
                let _ = write!(s, "{f} ");
            }
            if let Some((_, st)) = &stroke {
                let _ = write!(s, "{st} {} ", border.ops());
            }
            match cloudy(annot) {
                Some(cr) if closed => {
                    let _ = write!(s, "1 j {}{op}", cloud(&v, cr));
                }
                _ => {
                    let _ = write!(s, "1 j {}{}{op} ", polyline(&v), if closed { "h " } else { "" });
                }
            }
            if !closed && stroke.is_some() {
                let f = fill.as_ref().map(|(f, _)| f.as_str());
                s.push_str(&endings(annot, &v, border.width(), f));
            }
        }
        "Ink" => {
            let border = Border::read(annot);
            let (_, stroke) = AnnotColor::read(annot, b"C").or(&[0.0]).filter(|_| border.width() > 0.0)?;
            let list = annot.get::<Array<'_>>(b"InkList")?;
            let _ = write!(s, "{stroke} {} 1 J 1 j ", border.ops());
            let mut any = false;
            for path in list.iter::<Array<'_>>() {
                let p = points(&path.iter::<f32>().map(|v| v as f64).filter(|v| v.is_finite()).collect::<Vec<_>>());
                match p.len() {
                    0 => continue,
                    // A dot.
                    1 => {
                        let _ = write!(s, "{} m {} l ", pt(p[0]), pt(p[0] + Vec2::new(0.01, 0.0)));
                    }
                    _ => s.push_str(&polyline(&p)),
                }
                any = true;
            }
            if !any {
                return None;
            }
            s.push('S');
        }
        "Text" => {
            let rect = rect?;
            let (fill, _) = AnnotColor::read(annot, b"C").or(&[1.0, 0.85, 0.2])?;
            let name = annot.get::<Name<'_>>(b"Name").map(|n| n.as_str().to_string()).unwrap_or_default();
            let b = icon_box(rect);
            note_icon(&name, b, &fill, &mut s, &mut texts);
        }
        "FileAttachment" => {
            let rect = rect?;
            let (fill, stroke) = AnnotColor::read(annot, b"C").or(&[0.3, 0.35, 0.45])?;
            let name = annot.get::<Name<'_>>(b"Name").map(|n| n.as_str().to_string()).unwrap_or_default();
            attachment_icon(&name, icon_box(rect), &fill, &stroke, &mut s);
        }
        "Caret" => {
            let rect = rect?;
            let r = inner_rect(annot, rect);
            let (fill, _) = AnnotColor::read(annot, b"C").or(&[0.0, 0.0, 1.0])?;
            let (mx, h) = (r.center().x, r.height());
            let _ = write!(
                s,
                "{fill} {} m {} {} {} c {} {} {} c h f",
                pt(Point::new(r.x0, r.y0)),
                pt(Point::new(mx, r.y0 + h * 0.1)),
                pt(Point::new(mx, r.y0 + h * 0.5)),
                pt(Point::new(mx, r.y1)),
                pt(Point::new(mx, r.y0 + h * 0.5)),
                pt(Point::new(mx, r.y0 + h * 0.1)),
                pt(Point::new(r.x1, r.y0)),
            );
        }
        "Stamp" => {
            let rect = rect?;
            if rect.width() <= 2.0 || rect.height() <= 2.0 {
                return None;
            }
            let name = annot.get::<Name<'_>>(b"Name").map(|n| n.as_str().to_string()).unwrap_or_else(|| "Draft".into());
            let (label, default) = stamp_label(&name);
            let (fill, stroke) = AnnotColor::read(annot, b"C").or(&default)?;
            let lw = (rect.width().min(rect.height()) * 0.06).clamp(1.0, 6.0);
            let r = shrink(rect, lw);
            let _ = write!(s, "{stroke} {} w {}S", num(lw), rounded_rect(r, r.height().min(r.width()) * 0.18));
            texts.push(TextBlock {
                rect: shrink(r, lw * 1.5),
                clip: rect,
                size: 0.0,
                color: fill,
                text: label,
                align: Align::Center,
                valign: VAlign::Middle,
                wrap: false,
                comb: None,
                font: FontChoice::Standard(StandardFont::HelveticaBold),
            });
        }
        "Redact" => {
            let rect = rect?;
            let quads = quads(annot);
            let shapes: Vec<Vec<Point>> = if quads.is_empty() {
                vec![vec![Point::new(rect.x0, rect.y0), Point::new(rect.x1, rect.y0), Point::new(rect.x1, rect.y1), Point::new(rect.x0, rect.y1)]]
            } else {
                quads.iter().map(|q| quad_outline(q).to_vec()).collect()
            };
            let outline = match AnnotColor::read(annot, b"OC") {
                AnnotColor::Missing => AnnotColor::read(annot, b"C").or(&[1.0, 0.0, 0.0]),
                c => c.or(&[1.0, 0.0, 0.0]),
            };
            let fill = AnnotColor::read(annot, b"IC").given();
            let op = paint_op(fill.is_some(), outline.is_some())?;
            if let Some((f, _)) = &fill {
                let _ = write!(s, "{f} ");
            }
            if let Some((_, st)) = &outline {
                let _ = write!(s, "{st} 1 w ");
            }
            for shape in &shapes {
                s.push_str(&polygon(shape));
            }
            s.push_str(op);
            if let Some(text) = annot.get::<hayro_syntax::object::String<'_>>(b"OverlayText") {
                let style = text_style(annot, None, xref);
                texts.push(TextBlock {
                    rect: shrink(rect, 1.0),
                    clip: rect,
                    size: style.size,
                    color: style.color.clone().unwrap_or_else(|| "0 g".into()),
                    text: decode_text_string(text.as_ref()),
                    align: quadding(annot, None).or(style.align).unwrap_or(Align::Left),
                    valign: VAlign::Middle,
                    wrap: false,
                    comb: None,
                    font: style.font_choice(xref),
                });
            }
        }
        "Link" => {
            // Only an explicit border is drawn (the default `/Border
            // [0 0 1]` would frame every link of files that omit it).
            let rect = rect?;
            let border = Border::read(annot);
            if !border.explicit || border.width() <= 0.0 {
                return None;
            }
            let (_, stroke) = AnnotColor::read(annot, b"C").or(&[0.0])?;
            let half = border.width() / 2.0;
            if border.underline {
                let y = rect.y0 + half;
                let _ = write!(s, "{stroke} {} {} {} m {} {} l S", border.ops(), num(rect.x0), num(y), num(rect.x1), num(y));
            } else {
                let r = shrink(rect, half);
                if r.width() <= 0.0 || r.height() <= 0.0 {
                    return None;
                }
                let _ = write!(s, "{stroke} {} {}S", border.ops(), re(r));
            }
        }
        "FreeText" => {
            let rect = rect?;
            if rect.width() <= 0.0 || rect.height() <= 0.0 {
                return None;
            }
            let inner = inner_rect(annot, rect);
            let style = text_style(annot, None, xref);
            let color = style.color.clone().unwrap_or_else(|| "0 g".into());
            let stroke_color = color.replace(" rg", " RG").replace(" g", " G").replace(" k", " K");
            let border = Border::read(annot);
            // Background (`/C` is the background colour of a FreeText).
            if let Some((f, _)) = AnnotColor::read(annot, b"C").given() {
                let _ = write!(s, "{f} {}f ", re(inner));
            }
            if border.explicit && border.width() > 0.0 {
                let r = shrink(inner, border.width() / 2.0);
                if r.width() > 0.0 && r.height() > 0.0 {
                    let _ = write!(s, "{stroke_color} {} {}S ", border.ops(), re(r));
                }
            }
            // Callout line (`/CL`, 2 or 3 points) with its line ending.
            let cl = points(&numbers(annot, b"CL"));
            if cl.len() >= 2 {
                let w = if border.explicit { border.width().max(0.5) } else { 1.0 };
                let _ = write!(s, "{stroke_color} {} w {}S ", num(w), polyline(&cl));
                let [start, _] = line_endings(annot);
                let fill = AnnotColor::read(annot, b"IC").given().map(|(f, _)| f);
                s.push_str("[] 0 d ");
                s.push_str(&line_ending(&start, cl[0], cl[0] - cl[1], w, fill.as_deref()));
            }
            let text = annot
                .get::<hayro_syntax::object::String<'_>>(b"Contents")
                .map(|t| decode_text_string(t.as_ref()))
                .filter(|t| !t.trim().is_empty())
                .or_else(|| rich_text_of(annot).map(|(t, _)| t))
                .unwrap_or_default();
            if !text.trim().is_empty() {
                let pad = 2.0 + if border.explicit { border.width() } else { 0.0 };
                texts.push(TextBlock {
                    rect: shrink(inner, pad),
                    clip: inner,
                    size: if style.size > 0.0 { style.size } else { 12.0 },
                    color,
                    text,
                    align: style.align.or(quadding(annot, None)).unwrap_or(Align::Left),
                    valign: VAlign::Top,
                    wrap: true,
                    comb: None,
                    font: style.font_choice(xref),
                });
            }
            if s.is_empty() && texts.is_empty() {
                return None;
            }
        }
        "Widget" => {
            widget(annot, rect?, xref, &mut s, &mut texts)?;
        }
        _ => return None,
    }

    Some(Synthesized { content: s, opacity, blend_mode, texts })
}

/// The icon square of a `Text` or `FileAttachment` annotation: at most
/// 20 x 20 at the upper-left corner of the rectangle.
fn icon_box(rect: kurbo::Rect) -> kurbo::Rect {
    let w = if rect.width() > 0.0 { rect.width().min(20.0) } else { 20.0 };
    let h = if rect.height() > 0.0 { rect.height().min(20.0) } else { 20.0 };
    kurbo::Rect::new(rect.x0, rect.y1 - h, rect.x0 + w, rect.y1)
}

/// The `Text` annotation icons (`/Name`, 12.5.6.4): Note (default),
/// Comment, Key, Help, NewParagraph, Paragraph, Insert.
fn note_icon(name: &str, b: kurbo::Rect, fill: &str, s: &mut String, texts: &mut Vec<TextBlock>) {
    let p = |u: f64, v: f64| Point::new(b.x0 + u * b.width(), b.y0 + v * b.height());
    let (w, h) = (b.width(), b.height());
    let glyph = |text: &str, size: f64, rect: kurbo::Rect| TextBlock {
        rect,
        clip: b,
        size: size as f32,
        color: "0.1 g".into(),
        text: text.into(),
        align: Align::Center,
        valign: VAlign::Middle,
        wrap: false,
        comb: None,
        font: FontChoice::Standard(StandardFont::HelveticaBold),
    };
    match name {
        "Comment" => {
            let bubble = kurbo::Rect::new(b.x0 + w * 0.05, b.y0 + h * 0.3, b.x1 - w * 0.05, b.y1 - h * 0.05);
            let _ = write!(
                s,
                "{fill} 0 G 0.75 w 1 j {}{}B 0.25 G ",
                rounded_rect(bubble, h * 0.15),
                polygon(&[p(0.22, 0.32), p(0.15, 0.05), p(0.48, 0.32)])
            );
            for t in [0.75, 0.6, 0.45] {
                let _ = write!(s, "{}S ", polyline(&[p(0.22, t), p(0.78, t)]));
            }
        }
        "Key" => {
            let _ = write!(s, "{fill} 0 G 0.75 w {}B 0.15 G {} w 1 J ", rounded_rect(shrink(b, 0.5), h * 0.15), num(w * 0.09));
            s.push_str(&ellipse(kurbo::Rect::new(b.x0 + w * 0.12, b.y0 + h * 0.36, b.x0 + w * 0.42, b.y0 + h * 0.66)));
            let _ = write!(
                s,
                "S {}S {}S {}S",
                polyline(&[p(0.42, 0.51), p(0.88, 0.51)]),
                polyline(&[p(0.72, 0.51), p(0.72, 0.36)]),
                polyline(&[p(0.85, 0.51), p(0.85, 0.36)])
            );
        }
        "Help" => {
            let _ = write!(s, "{fill} 0 G 0.75 w {}B", ellipse(shrink(b, 0.5)));
            texts.push(glyph("?", h * 0.7, b));
        }
        "NewParagraph" => {
            let _ = write!(s, "{fill} 0 G 0.75 w {}B 0.1 g {}f", rounded_rect(shrink(b, 0.5), h * 0.15), polygon(&[p(0.3, 0.55), p(0.5, 0.88), p(0.7, 0.55)]));
            texts.push(glyph("NP", h * 0.36, kurbo::Rect::new(b.x0, b.y0, b.x1, b.y0 + h * 0.52)));
        }
        "Paragraph" => {
            let _ = write!(s, "{fill} 0 G 0.75 w {}B", rounded_rect(shrink(b, 0.5), h * 0.15));
            texts.push(glyph("\u{B6}", h * 0.75, b));
        }
        "Insert" => {
            let _ = write!(s, "{fill} 0 G 0.75 w {}B 0.1 g {}f", rounded_rect(shrink(b, 0.5), h * 0.15), polygon(&[p(0.2, 0.2), p(0.5, 0.82), p(0.8, 0.2), p(0.5, 0.42)]));
        }
        _ => {
            // Note: a sheet with lines.
            let _ = write!(s, "{fill} 0 G 0.75 w 0 j {}B 0.25 G 0.75 w ", re(shrink(b, 0.5)));
            for t in [0.72, 0.5, 0.28] {
                let _ = write!(s, "{}", polyline(&[p(0.2, t), p(0.8, t)]));
            }
            s.push('S');
        }
    }
}

/// The `FileAttachment` icons (`/Name`, 12.5.6.15): PushPin (default),
/// Paperclip, Graph, Tag.
fn attachment_icon(name: &str, b: kurbo::Rect, fill: &str, stroke: &str, s: &mut String) {
    let p = |u: f64, v: f64| Point::new(b.x0 + u * b.width(), b.y0 + v * b.height());
    let (w, h) = (b.width(), b.height());
    match name {
        "Paperclip" => {
            use std::f64::consts::PI;
            let _ = write!(s, "{stroke} {} w 1 J 1 j {} m ", num(w * 0.07), pt(p(0.62, 0.3)));
            let _ = write!(s, "{} l ", pt(p(0.62, 0.78)));
            let top = arc_ops(p(0.5, 0.78), w * 0.12, 0.0, PI, false);
            s.push_str(&top);
            let _ = write!(s, "{} l ", pt(p(0.38, 0.18)));
            s.push_str(&arc_ops(p(0.5, 0.18), w * 0.12, PI, PI, false));
            let _ = write!(s, "{} l S", pt(p(0.62, 0.7)));
        }
        "Graph" => {
            let _ = write!(s, "{stroke} {} w {}S {fill} ", num(w * 0.06), polyline(&[p(0.12, 0.92), p(0.12, 0.1), p(0.92, 0.1)]));
            for (x, top) in [(0.22, 0.4), (0.44, 0.7), (0.66, 0.55)] {
                s.push_str(&re(kurbo::Rect::new(b.x0 + x * w, b.y0 + 0.1 * h, b.x0 + (x + 0.16) * w, b.y0 + top * h)));
            }
            s.push('f');
        }
        "Tag" => {
            let _ = write!(
                s,
                "{fill} 0.2 G 0.75 w 1 j {}B 1 g {}f",
                polygon(&[p(0.04, 0.5), p(0.3, 0.82), p(0.96, 0.82), p(0.96, 0.18), p(0.3, 0.18)]),
                ellipse(kurbo::Rect::new(b.x0 + 0.2 * w, b.y0 + 0.42 * h, b.x0 + 0.34 * w, b.y0 + 0.58 * h))
            );
        }
        _ => {
            // PushPin: a round head, a collar and the needle.
            let _ = write!(s, "{stroke} {} w 1 J {}S ", num(w * 0.08), polyline(&[p(0.45, 0.45), p(0.12, 0.08)]));
            let _ = write!(s, "{fill} 0.2 G 0.6 w {}B ", polygon(&[p(0.32, 0.5), p(0.5, 0.68), p(0.62, 0.56), p(0.44, 0.38)]));
            let _ = write!(s, "{}B", ellipse(kurbo::Rect::new(b.x0 + 0.48 * w, b.y0 + 0.52 * h, b.x0 + 0.92 * w, b.y0 + 0.96 * h)));
        }
    }
}

/// The label of a named stamp ("NotApproved" -> "NOT APPROVED") and its
/// default colour (red for refusals and restrictions, green for approvals,
/// blue otherwise).
fn stamp_label(name: &str) -> (String, [f32; 3]) {
    let base = name.trim_start_matches('#');
    let base = base.strip_prefix("SB").or_else(|| base.strip_prefix("SH")).filter(|b| !b.is_empty()).unwrap_or(base);
    let mut label = String::new();
    let mut prev_lower = false;
    for c in base.chars() {
        if c == '_' || c == '-' {
            label.push(' ');
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower {
            label.push(' ');
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        label.extend(c.to_uppercase());
    }
    let color = match base {
        "NotApproved" | "Confidential" | "TopSecret" | "Expired" | "NotForPublicRelease" | "Void" | "Rejected" | "Draft" => [0.75, 0.1, 0.1],
        "Approved" | "Final" | "Completed" | "Sold" | "ForPublicRelease" | "Accepted" | "Reviewed" => [0.15, 0.5, 0.15],
        _ => [0.15, 0.25, 0.6],
    };
    (label, color)
}

/// An inheritable field attribute (12.7.4.1): the widget, then its
/// `/Parent` chain.
fn holder<'a>(d: &Dict<'a>, key: &[u8]) -> Option<Dict<'a>> {
    let mut cur = d.clone();
    for _ in 0..32 {
        if cur.contains_key(key) {
            return Some(cur);
        }
        cur = cur.get::<Dict<'a>>(b"Parent")?;
    }
    None
}

/// `inherited!(dict, T, key)`: an inheritable field attribute.
macro_rules! inherited {
    ($d:expr, $t:ty, $k:expr) => {
        holder($d, $k).and_then(|h| h.get::<$t>($k))
    };
}

fn acro_form<'a>(xref: &'a XRef) -> Option<Dict<'a>> {
    xref.get::<Dict<'a>>(xref.root_id())?.get::<Dict<'a>>(b"AcroForm")
}

/// `/Q` of the annotation (inherited for fields), else of the form.
fn quadding(annot: &Dict<'_>, form: Option<&Dict<'_>>) -> Option<Align> {
    let q = inherited!(annot, i64, b"Q").or_else(|| form?.get::<i64>(b"Q"))?;
    Some(match q {
        1 => Align::Center,
        2 => Align::Right,
        _ => Align::Left,
    })
}

/// A field without an appearance stream while the form says
/// `/NeedAppearances true`: background and border (`/MK`), the value of a
/// text or choice field, the caption of a push button, the mark of a check
/// box or radio button in its on state.
fn widget(annot: &Dict<'_>, rect: kurbo::Rect, xref: &XRef, s: &mut String, texts: &mut Vec<TextBlock>) -> Option<()> {
    let form = acro_form(xref)?;
    if !form.get::<bool>(b"NeedAppearances").unwrap_or(false) {
        return None;
    }
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return None;
    }
    let ft = inherited!(annot, Name<'_>, b"FT").map(|n| n.as_str().to_string()).unwrap_or_default();
    let ff = inherited!(annot, i64, b"Ff").unwrap_or(0) as u32;
    let mk = annot.get::<Dict<'_>>(b"MK").unwrap_or_default();
    let bg = AnnotColor::read(&mk, b"BG").given();
    let bc = AnnotColor::read(&mk, b"BC").given();
    let border = Border::read(annot);
    let bw = if bc.is_some() { if border.explicit { border.width() } else { 1.0 } } else { 0.0 };
    if let Some((f, _)) = &bg {
        let _ = write!(s, "{f} {}f ", re(rect));
    }
    if let Some((_, st)) = &bc
        && bw > 0.0
    {
        let _ = write!(s, "{st} {} {}S ", border.ops(), re(shrink(rect, bw / 2.0)));
    }
    let style = text_style(annot, Some(&form), xref);
    let color = style.color.clone().unwrap_or_else(|| "0 g".into());
    let inner = shrink(rect, bw + 1.0);
    let block = |text: String, wrap: bool, valign: VAlign, comb: Option<u32>, align: Align| TextBlock {
        rect: shrink(inner, 1.0),
        clip: shrink(rect, bw),
        size: style.size,
        color: color.clone(),
        text,
        align,
        valign,
        wrap,
        comb,
        font: style.font_choice(xref),
    };
    let align = quadding(annot, Some(&form)).unwrap_or(Align::Left);
    let string_value = |o: Object<'_>| match o {
        Object::String(t) => Some(decode_text_string(t.as_ref())),
        Object::Name(n) => Some(n.as_str().to_string()),
        _ => None,
    };
    match ft.as_str() {
        "Tx" => {
            let mut text = inherited!(annot, Object<'_>, b"V").and_then(string_value).unwrap_or_default();
            if text.is_empty() {
                return (!s.is_empty()).then_some(());
            }
            if ff & (1 << 13) != 0 {
                text = "\u{2022}".repeat(text.chars().count());
            }
            let multiline = ff & (1 << 12) != 0;
            let comb = (ff & (1 << 24) != 0 && !multiline)
                .then(|| inherited!(annot, i64, b"MaxLen"))
                .flatten()
                .filter(|n| *n > 0)
                .map(|n| n as u32);
            let valign = if multiline { VAlign::Top } else { VAlign::Middle };
            texts.push(block(text, multiline, valign, comb, align));
        }
        "Ch" => {
            let lines: Vec<String> = match inherited!(annot, Object<'_>, b"V") {
                Some(Object::Array(a)) => a.iter::<Object<'_>>().filter_map(string_value).collect(),
                Some(o) => string_value(o).into_iter().collect(),
                None => Vec::new(),
            };
            if !lines.is_empty() {
                let combo = ff & (1 << 17) != 0;
                let valign = if combo { VAlign::Middle } else { VAlign::Top };
                texts.push(block(lines.join("\n"), false, valign, None, align));
            }
        }
        "Btn" if ff & (1 << 16) != 0 => {
            if let Some(ca) = mk.get::<hayro_syntax::object::String<'_>>(b"CA") {
                texts.push(block(decode_text_string(ca.as_ref()), false, VAlign::Middle, None, Align::Center));
            }
        }
        "Btn" => {
            let radio = ff & (1 << 15) != 0;
            let off = |n: &Name<'_>| n.as_str() == "Off";
            let on = match annot.get::<Name<'_>>(b"AS") {
                Some(state) => !off(&state),
                None => !radio && inherited!(annot, Name<'_>, b"V").is_some_and(|v| !off(&v)),
            };
            if on {
                let mark = mk
                    .get::<hayro_syntax::object::String<'_>>(b"CA")
                    .and_then(|c| c.as_ref().first().copied())
                    .unwrap_or(if radio { b'l' } else { b'4' });
                let side = inner.width().min(inner.height()) * 0.8;
                let c = inner.center();
                let sq = kurbo::Rect::new(c.x - side / 2.0, c.y - side / 2.0, c.x + side / 2.0, c.y + side / 2.0);
                s.push_str(&check_mark(mark, sq, &color));
            }
        }
        _ => {}
    }
    (!s.is_empty() || !texts.is_empty()).then_some(())
}

/// The mark of a check box or radio button for its ZapfDingbats caption
/// character (`/MK /CA`): check (4), circle (l), cross (8), diamond (u),
/// square (n), star (H); others draw the check.
fn check_mark(mark: u8, b: kurbo::Rect, color: &str) -> String {
    let p = |u: f64, v: f64| Point::new(b.x0 + u * b.width(), b.y0 + v * b.height());
    let stroke = color.replace(" rg", " RG").replace(" g", " G").replace(" k", " K");
    let lw = num(b.width() * 0.14);
    match mark {
        b'l' => format!("{color} {}f ", ellipse(shrink(b, b.width() * 0.15))),
        b'8' => format!("{stroke} {lw} w 1 J {}{}S ", polyline(&[p(0.15, 0.15), p(0.85, 0.85)]), polyline(&[p(0.15, 0.85), p(0.85, 0.15)])),
        b'u' => format!("{color} {}f ", polygon(&[p(0.5, 0.0), p(1.0, 0.5), p(0.5, 1.0), p(0.0, 0.5)])),
        b'n' => format!("{color} {}f ", re(shrink(b, b.width() * 0.12))),
        b'H' => {
            let c = b.center();
            let r = b.width() / 2.0;
            let pts: Vec<Point> = (0..10)
                .map(|i| {
                    let a = std::f64::consts::FRAC_PI_2 + i as f64 * std::f64::consts::PI / 5.0;
                    let rr = if i % 2 == 0 { r } else { r * 0.4 };
                    Point::new(c.x + rr * a.cos(), c.y + rr * a.sin())
                })
                .collect();
            format!("{color} {}f ", polygon(&pts))
        }
        _ => format!("{stroke} {lw} w 1 J 1 j {}S ", polyline(&[p(0.12, 0.5), p(0.4, 0.18), p(0.9, 0.85)])),
    }
}

/// Text alignment (`/Q`, CSS `text-align`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VAlign {
    Top,
    Middle,
}

/// The font of synthesized text.
#[derive(Clone, Debug)]
enum FontChoice {
    Standard(StandardFont),
    Query(FallbackFontQuery),
}

impl FontChoice {
    fn query(&self) -> FontQuery {
        match self {
            Self::Standard(s) => FontQuery::Standard(*s),
            Self::Query(q) => FontQuery::Fallback(q.clone()),
        }
    }
}

/// Synthesized text, laid out when the font is known.
struct TextBlock {
    /// The box the text is laid out in.
    rect: kurbo::Rect,
    clip: kurbo::Rect,
    /// Font size; 0: fit the box.
    size: f32,
    /// Fill colour operator.
    color: String,
    text: String,
    align: Align,
    valign: VAlign,
    wrap: bool,
    /// Comb field: the number of cells.
    comb: Option<u32>,
    font: FontChoice,
}

/// Font, size, colour and alignment from `/DA`, `/DS` and `/RC`.
#[derive(Clone, Debug, Default)]
struct TextStyle {
    /// `/DA` font resource name or a CSS font family.
    font: Option<String>,
    size: f32,
    color: Option<String>,
    align: Option<Align>,
    bold: bool,
    italic: bool,
}

impl TextStyle {
    fn font_choice(&self, xref: &XRef) -> FontChoice {
        let name = self.font.as_deref().unwrap_or("Helv");
        font_for(name, self.bold, self.italic, xref)
    }
}

/// The style of an annotation's text: `/DA` (inherited for fields, else
/// the form's), then `/DS`, then the style attributes of `/RC`.
fn text_style(annot: &Dict<'_>, form: Option<&Dict<'_>>, xref: &XRef) -> TextStyle {
    let string = |d: &Dict<'_>, k: &[u8]| d.get::<hayro_syntax::object::String<'_>>(k).map(|s| decode_text_string(s.as_ref()));
    let form_owned = if form.is_none() { acro_form(xref) } else { None };
    let form = form.or(form_owned.as_ref());
    let da = inherited!(annot, hayro_syntax::object::String<'_>, b"DA")
        .map(|s| decode_text_string(s.as_ref()))
        .or_else(|| form.and_then(|f| string(f, b"DA")))
        .unwrap_or_default();
    let mut style = parse_da(&da);
    if let Some(ds) = string(annot, b"DS") {
        apply_css(&mut style, &ds);
    }
    if let Some((_, css)) = rich_text_of(annot) {
        apply_css(&mut style, &css);
    }
    style
}

/// The font for a `/DA` resource name (the usual Acrobat abbreviations,
/// else the form's `/DR` font of that name) or a CSS family.
fn font_for(name: &str, bold: bool, italic: bool, xref: &XRef) -> FontChoice {
    use StandardFont::*;
    let abbreviation = match name {
        "Helv" => Some(Helvetica),
        "HeBo" => Some(HelveticaBold),
        "HeOb" | "HeIt" => Some(HelveticaOblique),
        "HeBO" | "HeBI" => Some(HelveticaBoldOblique),
        "TiRo" => Some(TimesRoman),
        "TiBo" => Some(TimesBold),
        "TiIt" => Some(TimesItalic),
        "TiBI" => Some(TimesBoldItalic),
        "Cour" | "Co" => Some(Courier),
        "CoBo" => Some(CourierBold),
        "CoOb" | "CoIt" => Some(CourierOblique),
        "CoBO" | "CoBI" => Some(CourierBoldOblique),
        "ZaDb" => Some(ZapfDingBats),
        "Symb" => Some(Symbol),
        _ => None,
    };
    if let Some(s) = abbreviation {
        return FontChoice::Standard(s);
    }
    if let Some(dict) = acro_form(xref)
        .and_then(|f| f.get::<Dict<'_>>(b"DR"))
        .and_then(|dr| dr.get::<Dict<'_>>(b"Font"))
        .and_then(|fonts| fonts.get::<Dict<'_>>(name.as_bytes()))
    {
        let mut q = FallbackFontQuery::from_font_dict(&dict);
        if let Some(s) = q.post_script_name.as_deref().and_then(|n| standard_family(n, q.is_bold || bold, q.is_italic || italic)) {
            return FontChoice::Standard(s);
        }
        q.simple = true;
        q.is_bold |= bold;
        q.is_italic |= italic;
        return FontChoice::Query(q);
    }
    if let Some(s) = standard_family(name, bold, italic) {
        return FontChoice::Standard(s);
    }
    FontChoice::Query(FallbackFontQuery {
        post_script_name: Some(name.to_string()),
        font_family: Some(name.to_string()),
        is_bold: bold,
        font_weight: if bold { 700 } else { 400 },
        is_italic: italic,
        simple: true,
        ..FallbackFontQuery::default()
    })
}

/// A standard font for a family name like `Helvetica`, `Arial`, `Times`,
/// `Courier` or a CSS generic family.
fn standard_family(name: &str, bold: bool, italic: bool) -> Option<StandardFont> {
    use StandardFont::*;
    let base: String = name
        .split([',', '-'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    let lower = name.to_ascii_lowercase();
    let bold = bold || lower.contains("bold");
    let italic = italic || lower.contains("italic") || lower.contains("oblique");
    let family = match base.as_str() {
        "helvetica" | "arial" | "arialmt" | "sansserif" | "sans" => 0,
        "times" | "timesroman" | "timesnewroman" | "timesnewromanpsmt" | "serif" => 1,
        "courier" | "couriernew" | "monospace" => 2,
        _ => return None,
    };
    Some(match (family, bold, italic) {
        (0, false, false) => Helvetica,
        (0, true, false) => HelveticaBold,
        (0, false, true) => HelveticaOblique,
        (0, true, true) => HelveticaBoldOblique,
        (1, false, false) => TimesRoman,
        (1, true, false) => TimesBold,
        (1, false, true) => TimesItalic,
        (1, true, true) => TimesBoldItalic,
        (_, false, false) => Courier,
        (_, true, false) => CourierBold,
        (_, false, true) => CourierOblique,
        (_, true, true) => CourierBoldOblique,
    })
}

/// The font resource name, size and colour of a default appearance
/// string (`/DA`, e.g. `/Helv 12 Tf 0 0 1 rg`).
fn parse_da(da: &str) -> TextStyle {
    let tokens: Vec<&str> = da.split_ascii_whitespace().collect();
    let mut style = TextStyle::default();
    for (i, t) in tokens.iter().enumerate() {
        let operands = |n: usize| -> Option<Vec<f32>> {
            let start = i.checked_sub(n)?;
            tokens[start..i].iter().map(|v| v.parse::<f32>().ok().filter(|v| v.is_finite())).collect()
        };
        match *t {
            "Tf" => {
                if let Some(v) = operands(1) {
                    style.size = v[0].max(0.0);
                }
                if let Some(name) = i.checked_sub(2).and_then(|j| tokens[j].strip_prefix('/')) {
                    style.font = Some(name.to_string());
                }
            }
            "g" | "rg" | "k" => {
                let n = match *t {
                    "g" => 1,
                    "rg" => 3,
                    _ => 4,
                };
                if let Some(v) = operands(n) {
                    let list = v.iter().map(|c| num(c.clamp(0.0, 1.0) as f64)).collect::<Vec<_>>().join(" ");
                    style.color = Some(format!("{list} {t}"));
                }
            }
            _ => {}
        }
    }
    style
}

/// A CSS length in points ("12pt", "12.0", "16px").
fn css_length(v: &str) -> Option<f32> {
    let v = v.trim();
    let (n, scale) = if let Some(n) = v.strip_suffix("pt") {
        (n, 1.0)
    } else if let Some(n) = v.strip_suffix("px") {
        (n, 0.75)
    } else {
        (v, 1.0)
    };
    n.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).map(|v| v * scale)
}

/// A CSS colour (`#RRGGBB`, `#RGB`, `rgb(r, g, b)`, a few names) as fill
/// operators.
fn css_color(v: &str) -> Option<String> {
    let v = v.trim().to_ascii_lowercase();
    let rgb = if let Some(hex) = v.strip_prefix('#') {
        let digits: Vec<u32> = hex.chars().map(|c| c.to_digit(16)).collect::<Option<_>>()?;
        match digits.len() {
            6 => [(digits[0] * 16 + digits[1]) as f64 / 255.0, (digits[2] * 16 + digits[3]) as f64 / 255.0, (digits[4] * 16 + digits[5]) as f64 / 255.0],
            3 => [digits[0] as f64 / 15.0, digits[1] as f64 / 15.0, digits[2] as f64 / 15.0],
            _ => return None,
        }
    } else if let Some(inner) = v.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
        let c: Vec<f64> = inner.split(',').map(|x| x.trim().parse::<f64>().ok()).collect::<Option<_>>()?;
        if c.len() != 3 {
            return None;
        }
        [c[0] / 255.0, c[1] / 255.0, c[2] / 255.0]
    } else {
        match v.as_str() {
            "black" => [0.0, 0.0, 0.0],
            "white" => [1.0, 1.0, 1.0],
            "red" => [1.0, 0.0, 0.0],
            "green" => [0.0, 0.5, 0.0],
            "blue" => [0.0, 0.0, 1.0],
            "gray" | "grey" => [0.5, 0.5, 0.5],
            _ => return None,
        }
    };
    Some(format!("{} {} {} rg", num(rgb[0].clamp(0.0, 1.0)), num(rgb[1].clamp(0.0, 1.0)), num(rgb[2].clamp(0.0, 1.0))))
}

/// Apply CSS declarations (`/DS`, `/RC` style attributes): font size,
/// family, weight, style, colour and alignment.
fn apply_css(style: &mut TextStyle, css: &str) {
    for decl in css.split(';') {
        let Some((key, value)) = decl.split_once(':') else { continue };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "font-size" => {
                if let Some(v) = css_length(value) {
                    style.size = v;
                }
            }
            "color" => {
                if let Some(c) = css_color(value) {
                    style.color = Some(c);
                }
            }
            "text-align" => {
                style.align = match value.to_ascii_lowercase().as_str() {
                    "center" => Some(Align::Center),
                    "right" => Some(Align::Right),
                    _ => Some(Align::Left),
                };
            }
            "font-family" => {
                let fam = value.split(',').next().unwrap_or_default().trim().trim_matches(['\'', '"']);
                if !fam.is_empty() {
                    style.font = Some(fam.to_string());
                }
            }
            "font-weight" => style.bold = value == "bold" || value.parse::<u32>().is_ok_and(|w| w >= 600),
            "font-style" => style.italic = matches!(value, "italic" | "oblique"),
            "font" => {
                let mut family = Vec::new();
                for token in value.split_whitespace() {
                    match token {
                        "bold" | "bolder" => style.bold = true,
                        "italic" | "oblique" => style.italic = true,
                        "normal" => {}
                        t if t.starts_with(|c: char| c.is_ascii_digit() || c == '.') => {
                            if let Some(v) = css_length(t.split('/').next().unwrap_or(t)) {
                                style.size = v;
                            }
                        }
                        t => family.push(t),
                    }
                }
                let family = family.join(" ");
                let fam = family.split(',').next().unwrap_or_default().trim().trim_matches(['\'', '"']);
                if !fam.is_empty() {
                    style.font = Some(fam.to_string());
                }
            }
            _ => {}
        }
    }
}

/// `/RC` (rich text, 12.7.4.3): its plain text (paragraphs and `<br/>` as
/// line breaks, entities decoded) and its style attributes in document
/// order, as one CSS string.
fn rich_text_of(annot: &Dict<'_>) -> Option<(String, String)> {
    let raw = match annot.get::<Object<'_>>(b"RC")? {
        Object::String(s) => decode_text_string(s.as_ref()),
        Object::Stream(s) => decode_text_string(&s.decoded().ok()?),
        _ => return None,
    };
    Some(rich_text(&raw))
}

fn rich_text(xml: &str) -> (String, String) {
    let mut text = String::new();
    let mut css = String::new();
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        text.push_str(&rest[..lt]);
        let Some(gt) = rest[lt..].find('>') else {
            rest = "";
            break;
        };
        let tag = &rest[lt + 1..lt + gt];
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
        if (tag.starts_with('/') && matches!(name.as_str(), "p" | "div")) || name == "br" {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
        }
        for attr in ["style=\"", "style='"] {
            if let Some(i) = tag.find(attr) {
                let quote = attr.chars().last().unwrap();
                let value = &tag[i + attr.len()..];
                if let Some(end) = value.find(quote) {
                    css.push_str(&value[..end]);
                    css.push(';');
                }
            }
        }
        rest = &rest[lt + gt + 1..];
    }
    text.push_str(rest);
    (decode_entities(text.trim_end()), css)
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';').filter(|i| *i <= 10) else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..semi];
        let c = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{A0}'),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match c {
            Some(c) => out.push(c),
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// PDFDocEncoding (Annex D) code points that differ from Latin-1.
fn pdf_doc_char(b: u8) -> char {
    const LOW: [u16; 8] = [0x02D8, 0x02C7, 0x02C6, 0x02D9, 0x02DD, 0x02DB, 0x02DA, 0x02DC];
    const HIGH: [u16; 32] = [
        0x2022, 0x2020, 0x2021, 0x2026, 0x2014, 0x2013, 0x0192, 0x2044, 0x2039, 0x203A, 0x2212, 0x2030, 0x201E, 0x201C, 0x201D, 0x2018,
        0x2019, 0x201A, 0x2122, 0xFB01, 0xFB02, 0x0141, 0x0152, 0x0160, 0x0178, 0x017D, 0x0131, 0x0142, 0x0153, 0x0161, 0x017E, 0xFFFD,
    ];
    let u = match b {
        0x18..=0x1F => LOW[(b - 0x18) as usize] as u32,
        0x80..=0x9F => HIGH[(b - 0x80) as usize] as u32,
        0xA0 => 0x20AC,
        _ => b as u32,
    };
    char::from_u32(u).unwrap_or('\u{FFFD}')
}

/// A PDF text string: UTF-16BE with BOM (also UTF-16LE with BOM), UTF-8
/// with BOM, or PDFDocEncoding.
fn decode_text_string(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    bytes.iter().map(|b| pdf_doc_char(*b)).collect()
}

/// Lay out a text block with `font` (whose codes are Unicode scalar
/// values): word wrap, alignment, comb cells; returns the text operators
/// and the font size used.
fn layout_text(b: &TextBlock, font: &Font<'_>) -> (String, f32) {
    let adv1 = |c: char| font.code_advance(c as u32).x / UNITS_PER_EM as f64;
    let width_at_1 = |s: &str| s.chars().map(adv1).sum::<f64>();
    let (w, h) = (b.rect.width().max(1.0), b.rect.height().max(1.0));
    let text = b.text.replace("\r\n", "\n").replace('\r', "\n").replace('\t', " ");
    let paragraphs: Vec<&str> = text.split('\n').collect();

    let mut size = b.size as f64;
    if size <= 0.0 {
        size = if b.wrap {
            12.0
        } else {
            let widest = paragraphs.iter().map(|p| width_at_1(p)).fold(0.0, f64::max);
            let by_height = h / (paragraphs.len() as f64 * 1.17) * 0.95;
            let by_width = if widest > 0.0 { w / widest } else { by_height };
            by_height.min(by_width).clamp(2.0, 96.0)
        };
    }

    let mut lines: Vec<String> = Vec::new();
    for p in &paragraphs {
        if !b.wrap {
            lines.push(p.to_string());
            continue;
        }
        let max = w / size;
        let mut line = String::new();
        let mut line_w = 0.0;
        for word in p.split(' ') {
            let word_w = width_at_1(word);
            let space = if line.is_empty() { 0.0 } else { adv1(' ') };
            if !line.is_empty() && line_w + space + word_w > max {
                lines.push(std::mem::take(&mut line));
                line_w = 0.0;
            } else if !line.is_empty() {
                line.push(' ');
                line_w += space;
            }
            if word_w > max {
                // A word wider than the box: break it between characters.
                for c in word.chars() {
                    let cw = adv1(c);
                    if !line.is_empty() && line_w + cw > max {
                        lines.push(std::mem::take(&mut line));
                        line_w = 0.0;
                    }
                    line.push(c);
                    line_w += cw;
                }
            } else {
                line.push_str(word);
                line_w += word_w;
            }
        }
        lines.push(line);
    }

    let leading = size * 1.17;
    let ascent = size * 0.8;
    let first_baseline = match b.valign {
        VAlign::Top => b.rect.y1 - ascent,
        VAlign::Middle => {
            let total = leading * (lines.len().saturating_sub(1)) as f64 + size;
            b.rect.center().y + total / 2.0 - ascent
        }
    };
    let hex = |c: char| format!("{:08X}", c as u32);
    let mut s = format!(" q {}W n BT {} ", re(b.clip), b.color);
    for (i, line) in lines.iter().enumerate() {
        let y = first_baseline - leading * i as f64;
        if let Some(cells) = b.comb {
            let cell = w / cells as f64;
            for (k, c) in line.chars().take(cells as usize).enumerate() {
                let x = b.rect.x0 + cell * k as f64 + (cell - adv1(c) * size) / 2.0;
                let _ = write!(s, "1 0 0 1 {} {} Tm <{}> Tj ", num(x), num(y), hex(c));
            }
            continue;
        }
        let line_w = width_at_1(line) * size;
        let x = match b.align {
            Align::Left => b.rect.x0,
            Align::Center => b.rect.x0 + (w - line_w) / 2.0,
            Align::Right => b.rect.x1 - line_w,
        };
        let codes: String = line.chars().filter(|c| !c.is_control()).map(hex).collect();
        if !codes.is_empty() {
            let _ = write!(s, "1 0 0 1 {} {} Tm <{codes}> Tj ", num(x), num(y));
        }
    }
    s.push_str("ET Q");
    (s, size as f32)
}

/// Draw a made-up appearance (`fixed`: the `NoRotate` / `NoZoom`
/// adjustment in user space).
pub(crate) fn draw_synthesized<'a>(
    synth: &Synthesized,
    fixed: Affine,
    context: &mut Context<'a>,
    device: &mut dyn Device<'a>,
) {
    let resources = Resources::new(Dict::default());

    context.save_state();
    context.pre_concat_affine(fixed);
    context.push_root_transform();
    context.compositing_mut().blend_mode = synth.blend_mode;
    context.compositing_mut().soft_mask = None;
    context.fill_paint_mut().alpha = synth.opacity;
    context.stroke_paint_mut().alpha = synth.opacity;

    interpret_dyn(TypedIter::new(synth.content.as_bytes()), &resources, context, device);

    // Text: a Unicode font from the resolver for the requested font, with
    // the per-glyph fallback for characters it lacks.
    for block in &synth.texts {
        let font = context
            .interpreter_cache
            .font_cache
            .unicode_font(&block.font.query(), &context.settings.font_resolver)
            .or_else(|| {
                context
                    .interpreter_cache
                    .font_cache
                    .unicode_font(&FontQuery::Standard(StandardFont::Helvetica), &context.settings.font_resolver)
            });
        let Some(font) = font else { continue };
        let (ops, size) = layout_text(block, &font);
        context.save_state();
        context.text_state_mut().font = Some(TextStateFont::Font(font));
        context.text_state_mut().font_size = size;
        interpret_dyn(TypedIter::new(ops.as_bytes()), &resources, context, device);
        context.restore_state(device);
    }

    context.pop_root_transform();
    context.restore_state(device);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_formatted_for_content_streams() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(0.5), "0.5");
        assert_eq!(num(-0.00001), "0");
        assert_eq!(num(12.34567), "12.3457");
        assert_eq!(num(f64::NAN), "0");
    }

    #[test]
    fn default_appearance_strings() {
        let s = parse_da("/Helv 12 Tf 0 0 1 rg");
        assert_eq!((s.font.as_deref(), s.size, s.color.as_deref()), (Some("Helv"), 12.0, Some("0 0 1 rg")));
        let s = parse_da("0.5 g /F1 0 Tf");
        assert_eq!((s.font.as_deref(), s.size, s.color.as_deref()), (Some("F1"), 0.0, Some("0.5 g")));
        let s = parse_da("");
        assert_eq!((s.font, s.size, s.color), (None, 0.0, None));
    }

    #[test]
    fn text_strings() {
        assert_eq!(decode_text_string(b"abc"), "abc");
        assert_eq!(decode_text_string(&[0xFE, 0xFF, 0, b'h', 0x01, 0x0D]), "h\u{10d}");
        assert_eq!(decode_text_string(&[0xEF, 0xBB, 0xBF, 0xC4, 0x91]), "\u{111}");
        // PDFDocEncoding: 0x9D is scaron, 0x9E zcaron, 0x80 a bullet.
        assert_eq!(decode_text_string(&[0x9D, 0x9E, 0x80, 0xE9]), "\u{161}\u{17E}\u{2022}\u{E9}");
    }

    #[test]
    fn css_and_rich_text() {
        let mut s = TextStyle::default();
        apply_css(&mut s, "font: bold Arial,sans-serif 14.0pt; text-align:center; color:#FF0000");
        assert_eq!((s.size, s.bold, s.font.as_deref(), s.align), (14.0, true, Some("Arial"), Some(Align::Center)));
        assert_eq!(s.color.as_deref(), Some("1 0 0 rg"));
        let (text, css) = rich_text(
            "<?xml version=\"1.0\"?><body xmlns=\"http://www.w3.org/1999/xhtml\"><p style=\"font-size:9pt;color:#0000ff\">A &amp; B</p><p>&#269;ao<br/>x</p></body>",
        );
        assert_eq!(text, "A & B\n\u{10D}ao\nx");
        apply_css(&mut s, &css);
        assert_eq!((s.size, s.color.as_deref()), (9.0, Some("0 0 1 rg")));
    }

    #[test]
    fn stamp_labels() {
        assert_eq!(stamp_label("NotApproved").0, "NOT APPROVED");
        assert_eq!(stamp_label("SBForPublicRelease").0, "FOR PUBLIC RELEASE");
        assert_eq!(stamp_label("#Approved").1, [0.15, 0.5, 0.15]);
    }

    #[test]
    fn quad_outline_is_simple_for_any_order() {
        let ul = Point::new(0.0, 10.0);
        let ur = Point::new(10.0, 10.0);
        let ll = Point::new(0.0, 0.0);
        let lr = Point::new(10.0, 0.0);
        for q in [[ul, ur, ll, lr], [ll, lr, ur, ul]] {
            let o = quad_outline(&q);
            // Consecutive corners share an x or a y coordinate (no bow tie).
            for i in 0..4 {
                let (a, b) = (o[i], o[(i + 1) % 4]);
                assert!(a.x == b.x || a.y == b.y, "{o:?}");
            }
        }
    }

    #[test]
    fn cloud_bumps_face_outwards() {
        let square = [Point::new(0.0, 0.0), Point::new(40.0, 0.0), Point::new(40.0, 40.0), Point::new(0.0, 40.0)];
        for poly in [square.to_vec(), square.iter().rev().copied().collect()] {
            let ops = cloud(&poly, 4.0);
            // Every curve point lies outside (or on) the square, none deep inside.
            let nums: Vec<f64> = ops.split_whitespace().filter_map(|t| t.parse().ok()).collect();
            for p in nums.chunks_exact(2) {
                let inside = p[0] > 0.5 && p[0] < 39.5 && p[1] > 0.5 && p[1] < 39.5;
                assert!(!inside, "{p:?} inside: {ops}");
            }
            assert!(ops.matches(" c ").count() >= 12);
        }
    }
}
