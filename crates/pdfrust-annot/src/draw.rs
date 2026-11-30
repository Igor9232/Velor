//! Content-stream drawing for annotation appearances: paths, ellipses and
//! arcs as Bézier curves, cloudy borders (`/BE /S /C`), squiggly lines,
//! line endings (`/LE`) and wrapped text. Everything here is in the space
//! the appearance is drawn in (user space, or a box's own space).

use pdfrust_core::kurbo::{Affine, Point, Rect, Vec2};

use crate::model::LineEnding;

/// A content stream being written.
#[derive(Debug, Default, Clone)]
pub(crate) struct Pen {
    pub s: String,
}

pub(crate) fn fmt_num(v: f64) -> String {
    // Four decimals are far below a device pixel; keeps the streams short.
    let r = (v * 10_000.0).round() / 10_000.0;
    let mut b = Vec::new();
    crate::obj::write_real(&mut b, if r == 0.0 { 0.0 } else { r });
    String::from_utf8(b).unwrap_or_else(|_| "0".into())
}

impl Pen {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn raw(&mut self, s: &str) -> &mut Self {
        self.s.push_str(s);
        self
    }

    pub fn n(&mut self, v: f64) -> &mut Self {
        self.s.push_str(&fmt_num(v));
        self.s.push(' ');
        self
    }

    pub fn p(&mut self, p: Point) -> &mut Self {
        self.n(p.x).n(p.y)
    }

    pub fn move_to(&mut self, p: Point) -> &mut Self {
        self.p(p).raw("m\n")
    }

    pub fn line_to(&mut self, p: Point) -> &mut Self {
        self.p(p).raw("l\n")
    }

    pub fn curve_to(&mut self, c1: Point, c2: Point, p: Point) -> &mut Self {
        self.p(c1).p(c2).p(p).raw("c\n")
    }

    pub fn close(&mut self) -> &mut Self {
        self.raw("h\n")
    }

    pub fn stroke(&mut self) -> &mut Self {
        self.raw("S\n")
    }

    pub fn fill(&mut self) -> &mut Self {
        self.raw("f\n")
    }

    pub fn fill_stroke(&mut self) -> &mut Self {
        self.raw("B\n")
    }

    /// Fill (with `fill`), stroke (with `stroke`) or both, the path drawn.
    pub fn paint(&mut self, fill: bool, stroke: bool) -> &mut Self {
        match (fill, stroke) {
            (true, true) => self.fill_stroke(),
            (true, false) => self.fill(),
            (false, true) => self.stroke(),
            (false, false) => self.raw("n\n"),
        }
    }

    pub fn save(&mut self) -> &mut Self {
        self.raw("q\n")
    }

    pub fn restore(&mut self) -> &mut Self {
        self.raw("Q\n")
    }

    pub fn cm(&mut self, m: Affine) -> &mut Self {
        for c in m.as_coeffs() {
            self.n(c);
        }
        self.raw("cm\n")
    }

    pub fn rgb(&mut self, c: [f32; 3], stroke: bool) -> &mut Self {
        for v in c {
            self.n(v.clamp(0.0, 1.0) as f64);
        }
        self.raw(if stroke { "RG\n" } else { "rg\n" })
    }

    pub fn width(&mut self, w: f64) -> &mut Self {
        self.n(w).raw("w\n")
    }

    /// A dash pattern (empty: solid).
    pub fn dash(&mut self, d: &[f64]) -> &mut Self {
        self.s.push('[');
        for (i, v) in d.iter().enumerate() {
            if i > 0 {
                self.s.push(' ');
            }
            self.s.push_str(&fmt_num(*v));
        }
        self.raw("] 0 d\n")
    }

    /// Line cap and join: 0 butt/miter, 1 round, 2 square/bevel.
    pub fn cap_join(&mut self, cap: u8, join: u8) -> &mut Self {
        self.s.push_str(&format!("{cap} J {join} j\n"));
        self
    }

    pub fn gs(&mut self, name: &str) -> &mut Self {
        self.s.push('/');
        self.s.push_str(name);
        self.raw(" gs\n")
    }

    pub fn rect(&mut self, r: Rect) -> &mut Self {
        self.n(r.x0).n(r.y0).n(r.width()).n(r.height()).raw("re\n")
    }

    pub fn polyline(&mut self, pts: &[Point], close: bool) -> &mut Self {
        if let Some((&first, rest)) = pts.split_first() {
            self.move_to(first);
            if rest.is_empty() {
                // A dot: a zero-length segment shows with round caps.
                self.line_to(first);
            }
            for &p in rest {
                self.line_to(p);
            }
            if close {
                self.close();
            }
        }
        self
    }

    /// An ellipse inscribed in `r` (four Bézier curves).
    pub fn ellipse(&mut self, r: Rect) -> &mut Self {
        const K: f64 = 0.552_284_749_830_793_6;
        let (cx, cy) = (r.center().x, r.center().y);
        let (a, b) = (r.width() * 0.5, r.height() * 0.5);
        self.move_to(Point::new(cx + a, cy));
        self.curve_to(Point::new(cx + a, cy + b * K), Point::new(cx + a * K, cy + b), Point::new(cx, cy + b));
        self.curve_to(Point::new(cx - a * K, cy + b), Point::new(cx - a, cy + b * K), Point::new(cx - a, cy));
        self.curve_to(Point::new(cx - a, cy - b * K), Point::new(cx - a * K, cy - b), Point::new(cx, cy - b));
        self.curve_to(Point::new(cx + a * K, cy - b), Point::new(cx + a, cy - b * K), Point::new(cx + a, cy));
        self.close()
    }

    /// A circular arc about `c` from angle `a0` sweeping `sweep` radians
    /// (counter-clockwise when positive), continuing the current path (the
    /// current point is the arc's start).
    pub fn arc(&mut self, c: Point, r: f64, a0: f64, sweep: f64) -> &mut Self {
        let n = (sweep.abs() / std::f64::consts::FRAC_PI_2).ceil().max(1.0) as usize;
        let d = sweep / n as f64;
        let k = 4.0 / 3.0 * (d / 4.0).tan();
        let mut a = a0;
        for _ in 0..n {
            let (s0, c0) = a.sin_cos();
            let (s1, c1) = (a + d).sin_cos();
            let p0 = Point::new(c.x + r * c0, c.y + r * s0);
            let p1 = Point::new(c.x + r * c1, c.y + r * s1);
            let c1p = Point::new(p0.x - k * r * s0, p0.y + k * r * c0);
            let c2p = Point::new(p1.x + k * r * s1, p1.y - k * r * c1);
            self.curve_to(c1p, c2p, p1);
            a += d;
        }
        self
    }
}

/// The signed area of a polygon (positive: counter-clockwise, y up).
pub(crate) fn signed_area(pts: &[Point]) -> f64 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    let mut a = 0.0;
    for i in 0..n {
        let (p, q) = (pts[i], pts[(i + 1) % n]);
        a += p.x * q.y - q.x * p.y;
    }
    a * 0.5
}

/// The sweep of each bump of a cloudy border (more than a half circle, so
/// that neighbouring bumps meet in a point, as clouds are drawn).
const CLOUD_SWEEP: f64 = 220.0 * std::f64::consts::PI / 180.0;

/// The radius of the bumps of a cloudy border of intensity `intensity`
/// (`/BE /I`, 0..2) and line width `w` (both in the drawing's units).
pub(crate) fn cloud_radius(intensity: f64, w: f64) -> f64 {
    3.0 + 3.0 * intensity.clamp(0.0, 2.0) + w * 0.5
}

/// How far a cloudy border reaches outside its polygon.
pub(crate) fn cloud_reach(intensity: f64, w: f64) -> f64 {
    let r = cloud_radius(intensity, w);
    r * (1.0 - (CLOUD_SWEEP * 0.5).cos()) + w * 0.5
}

/// Points around a closed polygon where the bumps of a cloud meet: every
/// edge divided into equal parts of about `step`, the corners included.
fn cloud_points_polygon(poly: &[Point], step: f64) -> Vec<Point> {
    let mut out = Vec::new();
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + 1) % n]);
        let len = (b - a).hypot();
        if len < 1e-9 {
            continue;
        }
        let parts = (len / step).round().max(1.0) as usize;
        for k in 0..parts {
            out.push(a + (b - a) * (k as f64 / parts as f64));
        }
    }
    out
}

/// Points evenly spaced (about `step`) around a closed curve given as a
/// fine polyline.
fn resample_closed(curve: &[Point], step: f64) -> Vec<Point> {
    let n = curve.len();
    if n < 3 {
        return curve.to_vec();
    }
    let total: f64 = (0..n).map(|i| (curve[(i + 1) % n] - curve[i]).hypot()).sum();
    let m = (total / step).round().max(4.0) as usize;
    let spacing = total / m as f64;
    let mut out = Vec::with_capacity(m);
    let mut target = 0.0;
    let mut walked = 0.0;
    for i in 0..n {
        let (a, b) = (curve[i], curve[(i + 1) % n]);
        let len = (b - a).hypot();
        while target <= walked + len && out.len() < m {
            let t = if len > 0.0 { (target - walked) / len } else { 0.0 };
            out.push(a + (b - a) * t);
            target += spacing;
        }
        walked += len;
    }
    out
}

/// A cloud through `pts` (closed, any orientation): one bump between each
/// two neighbours, bulging outwards.
fn cloud_through(pen: &mut Pen, pts: &[Point]) {
    if pts.len() < 2 {
        return;
    }
    let ccw = signed_area(pts) >= 0.0;
    let n = pts.len();
    pen.move_to(pts[0]);
    for i in 0..n {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        let chord = b - a;
        let l = chord.hypot();
        if l < 1e-9 {
            continue;
        }
        let half = l * 0.5;
        let r = half / (CLOUD_SWEEP * 0.5).sin();
        let dir = chord / l;
        // Left of the direction of travel: inside for a counter-clockwise
        // polygon. The centre is beyond the chord (outside) since the
        // sweep is more than a half circle.
        let left = Vec2::new(-dir.y, dir.x);
        let inward = if ccw { left } else { -left };
        let mid = a.midpoint(b);
        let c = mid + inward * (r * (CLOUD_SWEEP * 0.5).cos());
        let a0 = (a.y - c.y).atan2(a.x - c.x);
        // Around the outside: counter-clockwise for a counter-clockwise
        // polygon, clockwise otherwise.
        let sweep = if ccw { CLOUD_SWEEP } else { -CLOUD_SWEEP };
        pen.arc(c, r, a0, sweep);
    }
    pen.close();
}

/// A cloudy outline of a closed polygon.
pub(crate) fn cloud_polygon(pen: &mut Pen, poly: &[Point], intensity: f64, w: f64) {
    let r = cloud_radius(intensity, w);
    let step = 2.0 * r * (CLOUD_SWEEP * 0.5).sin();
    let pts = cloud_points_polygon(poly, step);
    cloud_through(pen, &pts);
}

/// A cloudy outline of the ellipse inscribed in `rect`.
pub(crate) fn cloud_ellipse(pen: &mut Pen, rect: Rect, intensity: f64, w: f64) {
    let r = cloud_radius(intensity, w);
    let step = 2.0 * r * (CLOUD_SWEEP * 0.5).sin();
    let c = rect.center();
    let (a, b) = (rect.width() * 0.5, rect.height() * 0.5);
    let fine: Vec<Point> = (0..720)
        .map(|i| {
            let t = i as f64 / 720.0 * std::f64::consts::TAU;
            Point::new(c.x + a * t.cos(), c.y + b * t.sin())
        })
        .collect();
    let pts = resample_closed(&fine, step);
    cloud_through(pen, &pts);
}

/// A wavy line from `a` to `b` (amplitude `amp` to either side, a full wave
/// every `period`), as a polyline fine enough to look smooth.
pub(crate) fn wavy(pen: &mut Pen, a: Point, b: Point, amp: f64, period: f64) {
    let d = b - a;
    let len = d.hypot();
    if len < 1e-9 {
        return;
    }
    let dir = d / len;
    let nrm = Vec2::new(-dir.y, dir.x);
    let waves = (len / period).max(1.0);
    let samples = (waves * 12.0).ceil() as usize;
    for i in 0..=samples {
        let t = i as f64 / samples as f64;
        let p = a + d * t + nrm * (amp * (t * waves * std::f64::consts::TAU).sin());
        if i == 0 {
            pen.move_to(p);
        } else {
            pen.line_to(p);
        }
    }
    pen.stroke();
}

/// The length of a line ending's figure for line width `w`.
pub(crate) fn ending_size(w: f64) -> f64 {
    6.0 + 3.0 * w
}

fn rot(v: Vec2, a: f64) -> Vec2 {
    let (s, c) = a.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

/// The points a line ending reaches (for the bounding box).
pub(crate) fn ending_points(kind: LineEnding, tip: Point, out_dir: Vec2, w: f64) -> Vec<Point> {
    let s = ending_size(w);
    let d = out_dir;
    let deg30 = std::f64::consts::PI / 6.0;
    match kind {
        LineEnding::None => vec![tip],
        LineEnding::OpenArrow | LineEnding::ClosedArrow => {
            vec![tip, tip - rot(d, deg30) * s, tip - rot(d, -deg30) * s]
        }
        LineEnding::ROpenArrow | LineEnding::RClosedArrow => {
            vec![tip, tip + rot(d, deg30) * s, tip + rot(d, -deg30) * s]
        }
        LineEnding::Circle => {
            let r = s * 0.3;
            vec![tip + Vec2::new(r, r), tip - Vec2::new(r, r)]
        }
        LineEnding::Square => {
            let h = s * 0.3;
            let n = Vec2::new(-d.y, d.x);
            vec![tip + d * h + n * h, tip + d * h - n * h, tip - d * h - n * h, tip - d * h + n * h]
        }
        LineEnding::Diamond => {
            let h = s * 0.4;
            let n = Vec2::new(-d.y, d.x);
            vec![tip + d * h, tip + n * h, tip - d * h, tip - n * h]
        }
        LineEnding::Butt => {
            let n = Vec2::new(-d.y, d.x);
            vec![tip + n * (s * 0.5), tip - n * (s * 0.5)]
        }
        LineEnding::Slash => {
            let n = rot(Vec2::new(-d.y, d.x), -deg30);
            vec![tip + n * (s * 0.5), tip - n * (s * 0.5)]
        }
    }
}

/// Draw a line ending at `tip`; `out_dir` points from the line to the tip.
/// Closed figures are filled with `fill` when given (the stroke colour and
/// width are set already, the fill colour too).
pub(crate) fn ending(pen: &mut Pen, kind: LineEnding, tip: Point, out_dir: Vec2, w: f64, fill: bool) {
    let pts = ending_points(kind, tip, out_dir, w);
    match kind {
        LineEnding::None => {}
        LineEnding::OpenArrow | LineEnding::ROpenArrow => {
            pen.move_to(pts[1]).line_to(pts[0]).line_to(pts[2]).stroke();
        }
        LineEnding::ClosedArrow | LineEnding::RClosedArrow | LineEnding::Square | LineEnding::Diamond => {
            let poly: Vec<Point> = if matches!(kind, LineEnding::ClosedArrow | LineEnding::RClosedArrow) {
                vec![pts[1], pts[0], pts[2]]
            } else {
                pts
            };
            pen.polyline(&poly, true).paint(fill, true);
        }
        LineEnding::Circle => {
            let r = ending_size(w) * 0.3;
            pen.ellipse(Rect::new(tip.x - r, tip.y - r, tip.x + r, tip.y + r)).paint(fill, true);
        }
        LineEnding::Butt | LineEnding::Slash => {
            pen.move_to(pts[0]).line_to(pts[1]).stroke();
        }
    }
}

/// Lines of `text` wrapped to `width` (in the units of `measure`), at
/// spaces where possible, inside words where a word is wider than a line.
/// Explicit line breaks are kept.
pub(crate) fn wrap(text: &str, width: f64, measure: &dyn Fn(&str) -> f64) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        if width <= 0.0 {
            out.push(para.to_string());
            continue;
        }
        let mut line = String::new();
        for word in para.split(' ') {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if measure(&candidate) <= width || line.is_empty() && measure(word) <= width {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            // The word alone; broken where it does not fit.
            let mut part = String::new();
            for c in word.chars() {
                let mut next = part.clone();
                next.push(c);
                if measure(&next) > width && !part.is_empty() {
                    out.push(std::mem::take(&mut part));
                    part.push(c);
                } else {
                    part = next;
                }
            }
            line = part;
        }
        out.push(line);
    }
    out
}

/// Escape text for XML (rich text, `/RC`).
pub(crate) fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

/// `#rrggbb` of a colour.
pub(crate) fn hex_color(c: [f32; 3]) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02X}{:02X}{:02X}", b(c[0]), b(c[1]), b(c[2]))
}

/// The colour of `#rgb` / `#rrggbb` / `rgb(r,g,b)`.
pub(crate) fn parse_css_color(s: &str) -> Option<[f32; 3]> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix('#') {
        let v = |i: usize, n: usize| u8::from_str_radix(h.get(i..i + n)?, 16).ok();
        return match h.len() {
            6 => Some([v(0, 2)? as f32 / 255.0, v(2, 2)? as f32 / 255.0, v(4, 2)? as f32 / 255.0]),
            3 => Some([v(0, 1)? as f32 / 15.0, v(1, 1)? as f32 / 15.0, v(2, 1)? as f32 / 15.0]),
            _ => None,
        };
    }
    let inner = s.strip_prefix("rgb(")?.strip_suffix(')')?;
    let v: Vec<f32> = inner.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).collect();
    (v.len() == 3).then(|| [v[0] / 255.0, v[1] / 255.0, v[2] / 255.0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_keeps_words_and_breaks_long_ones() {
        let m = |s: &str| s.chars().count() as f64;
        assert_eq!(wrap("aa bb cc", 5.0, &m), ["aa bb", "cc"]);
        assert_eq!(wrap("abcdefgh", 3.0, &m), ["abc", "def", "gh"]);
        assert_eq!(wrap("a\nb", 10.0, &m), ["a", "b"]);
        assert_eq!(wrap("", 10.0, &m), [""]);
    }

    #[test]
    fn clouds_bulge_outwards_for_both_orientations() {
        let sq = [Point::new(0.0, 0.0), Point::new(100.0, 0.0), Point::new(100.0, 100.0), Point::new(0.0, 100.0)];
        for poly in [sq.to_vec(), sq.iter().rev().copied().collect::<Vec<_>>()] {
            let mut p = Pen::new();
            cloud_polygon(&mut p, &poly, 1.0, 1.0);
            // Every control point and end point is outside or on the square
            // (within the reach of the bumps), never deep inside.
            let nums: Vec<f64> = p.s.split_whitespace().filter_map(|t| t.parse().ok()).collect();
            let reach = cloud_reach(1.0, 1.0);
            for c in nums.chunks(2).filter(|c| c.len() == 2) {
                let (x, y) = (c[0], c[1]);
                let inside_depth = x.min(y).min(100.0 - x).min(100.0 - y);
                assert!(inside_depth < 1.0, "point ({x}, {y}) is inside");
                assert!(x > -reach - 3.0 && x < 100.0 + reach + 3.0);
            }
        }
    }

    #[test]
    fn css_colours() {
        assert_eq!(parse_css_color("#FF0000"), Some([1.0, 0.0, 0.0]));
        assert_eq!(hex_color([0.0, 0.5, 1.0]), "#0080FF");
        assert_eq!(parse_css_color("rgb(255, 0, 0)"), Some([1.0, 0.0, 0.0]));
    }
}
