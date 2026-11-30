//! Rulers along the page area and guides on the pages.
//!
//! A ruler measures the page nearest the centre of the view (the "focus"
//! page) from the top left corner of its TrimBox (the CropBox when it has
//! none), in page space (points, `/UserUnit` applied, y down), shown in
//! millimetres, points or inches. The view turns pages by quarter turns
//! only, so each screen axis runs along one page axis: [`AxisMap`] is that
//! linear map.
//!
//! Guides are positions on a page axis measured from the same corner; they
//! are drawn on every page (each from its own corner) and the measure tools
//! snap to them. They last for the session of one document.

use pdfrust_core::kurbo::{Affine, Point};

/// Thickness of a ruler, points.
pub const RULER_PT: f32 = 18.0;

/// Page coordinate along `axis` (0: x, 1: y) of a screen coordinate `s`
/// along one screen axis: `k * s + c`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AxisMap {
    pub axis: usize,
    pub k: f64,
    pub c: f64,
}

impl AxisMap {
    pub fn page(&self, s: f64) -> f64 {
        self.k * s + self.c
    }

    pub fn screen(&self, v: f64) -> f64 {
        if self.k == 0.0 { 0.0 } else { (v - self.c) / self.k }
    }
}

/// The maps of screen x and screen y of a page whose page-to-screen
/// transform is `m` (a scale, quarter turns and a translation).
pub fn axis_maps(m: Affine) -> (AxisMap, AxisMap) {
    let [a, b, c, d, e, f] = m.inverse().as_coeffs();
    // page.x = a sx + c sy + e, page.y = b sx + d sy + f
    let x = if a.abs() >= b.abs() { AxisMap { axis: 0, k: a, c: e } } else { AxisMap { axis: 1, k: b, c: f } };
    let y = if d.abs() >= c.abs() { AxisMap { axis: 1, k: d, c: f } } else { AxisMap { axis: 0, k: c, c: e } };
    (x, y)
}

/// The smallest of 1, 2, 5 times a power of ten that is at least `min`.
pub fn nice_step(min: f64) -> f64 {
    if !(min > 0.0) || !min.is_finite() {
        return 1.0;
    }
    let p = 10f64.powf(min.log10().floor());
    for m in [1.0, 2.0, 5.0, 10.0] {
        if m * p >= min * (1.0 - 1e-9) {
            return m * p;
        }
    }
    10.0 * p
}

/// A tick of a ruler: where (screen), whether it carries a label, and its
/// value in the ruler's unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tick {
    pub s: f64,
    pub major: bool,
    pub value: f64,
}

/// The ticks of a ruler over screen coordinates `s0..s1`: values in the
/// unit (`per_pt` units per point) from `origin` (page units); labelled
/// ticks at least `min_major_px` apart, minor ticks between them.
pub fn ticks(map: &AxisMap, origin: f64, per_pt: f64, s0: f64, s1: f64, min_major_px: f64) -> (f64, Vec<Tick>) {
    let units_per_px = map.k.abs() * per_pt;
    if !(units_per_px > 0.0) || !units_per_px.is_finite() || s1 <= s0 {
        return (1.0, Vec::new());
    }
    let major = nice_step(min_major_px * units_per_px);
    let mantissa = major / 10f64.powf(major.log10().floor());
    let minor = if (mantissa - 2.0).abs() < 1e-6 { major / 4.0 } else { major / 5.0 };
    let minor = if minor / units_per_px < 4.0 { major } else { minor };
    let value = |s: f64| (map.page(s) - origin) * per_pt;
    let (va, vb) = (value(s0), value(s1));
    let (lo, hi) = (va.min(vb), va.max(vb));
    let mut out = Vec::new();
    let first = (lo / minor).ceil() as i64;
    let last = (hi / minor).floor() as i64;
    if last - first > 2000 {
        return (major, out);
    }
    for i in first..=last {
        let v = i as f64 * minor;
        let s = map.screen(v / per_pt + origin);
        let r = v / major;
        out.push(Tick { s, major: (r - r.round()).abs() < 1e-6, value: v });
    }
    out.sort_by(|a, b| a.s.total_cmp(&b.s));
    (major, out)
}

/// A tick's label: as many decimals as the step needs.
pub fn label(v: f64, step: f64) -> String {
    let decimals = if step >= 1.0 { 0 } else { (-step.log10()).ceil().clamp(0.0, 4.0) as usize };
    let v = if v.abs() < step * 1e-6 { 0.0 } else { v };
    crate::l10n::num(v, decimals)
}

/// A guide: a position along page axis `axis`, page units from the page's
/// ruler origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Guide {
    pub axis: usize,
    pub pos: f64,
}

/// `p` moved onto guides within `tolerance` (each axis on its own);
/// `origin` is the page's ruler origin. Returns the point and whether it
/// moved.
pub fn snap_to_guides(p: Point, guides: &[Guide], origin: Point, tolerance: f64) -> (Point, bool) {
    let mut out = p;
    let mut moved = false;
    for axis in 0..2 {
        let v = if axis == 0 { p.x } else { p.y };
        let o = if axis == 0 { origin.x } else { origin.y };
        let best = guides
            .iter()
            .filter(|g| g.axis == axis)
            .map(|g| (o + g.pos, (o + g.pos - v).abs()))
            .filter(|(_, d)| *d <= tolerance)
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((at, _)) = best {
            if axis == 0 {
                out.x = at;
            } else {
                out.y = at;
            }
            moved = true;
        }
    }
    (out, moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_steps() {
        assert_eq!(nice_step(0.7), 1.0);
        assert_eq!(nice_step(1.0), 1.0);
        assert_eq!(nice_step(1.3), 2.0);
        assert_eq!(nice_step(3.0), 5.0);
        assert_eq!(nice_step(7.0), 10.0);
        assert!((nice_step(0.013) - 0.02).abs() < 1e-12);
        assert_eq!(nice_step(0.0), 1.0);
    }

    /// Unturned: screen x is page x; a quarter turn: screen x runs along
    /// page y (down the page is to the left).
    #[test]
    fn axes_follow_the_turn() {
        let m = Affine::translate((100.0, 50.0)) * Affine::scale(2.0);
        let (x, y) = axis_maps(m);
        assert_eq!((x.axis, y.axis), (0, 1));
        assert!((x.page(300.0) - 100.0).abs() < 1e-9 && (y.page(50.0)).abs() < 1e-9);
        assert!((x.screen(100.0) - 300.0).abs() < 1e-9);
        // 90 degrees clockwise: page (px, py) -> screen (h - py, px).
        let h = 842.0;
        let turn = Affine::new([0.0, 1.0, -1.0, 0.0, h, 0.0]);
        let (x, y) = axis_maps(turn);
        assert_eq!((x.axis, y.axis), (1, 0));
        // Screen x = h - py.
        assert!((x.page(h - 100.0) - 100.0).abs() < 1e-9);
        assert!((y.page(30.0) - 30.0).abs() < 1e-9);
    }

    #[test]
    fn ticks_in_millimetres_from_the_trim_corner() {
        // 1 px = 1 pt; origin 8.5 pt (3 mm) from the page edge.
        let map = AxisMap { axis: 0, k: 1.0, c: 0.0 };
        let per_pt = 25.4 / 72.0;
        let (major, t) = ticks(&map, 8.5, per_pt, -30.0, 300.0, 50.0);
        // 50 px are 17.6 mm: labels every 20 mm.
        assert_eq!(major, 20.0);
        let zero = t.iter().find(|t| t.major && t.value == 0.0).expect("zero tick");
        assert!((zero.s - 8.5).abs() < 1e-9);
        let twenty = t.iter().find(|t| t.major && (t.value - 20.0).abs() < 1e-9).expect("20 mm");
        assert!((twenty.s - (8.5 + 20.0 / per_pt)).abs() < 1e-6);
        // Negative values left of the origin; minor ticks every 5 mm (a
        // step of 2 is quartered).
        assert!(t.first().unwrap().value < 0.0);
        assert!(t.windows(2).all(|w| w[0].s <= w[1].s));
        assert!(t.iter().any(|t| !t.major && (t.value - 5.0).abs() < 1e-9));
        assert!(!t.iter().any(|t| (t.value - 4.0).abs() < 1e-9));
        assert_eq!(label(20.0, 20.0), "20");
        assert_eq!(label(0.25, 0.05), "0.25");
    }

    #[test]
    fn guides_snap_per_axis() {
        let g = [Guide { axis: 0, pos: 10.0 }, Guide { axis: 1, pos: 100.0 }, Guide { axis: 0, pos: 12.0 }];
        let o = Point::new(5.0, 5.0);
        let (p, moved) = snap_to_guides(Point::new(16.5, 300.0), &g, o, 1.0);
        assert!(moved && p == Point::new(17.0, 300.0));
        let (p, moved) = snap_to_guides(Point::new(50.0, 104.5), &g, o, 1.0);
        assert!(moved && p == Point::new(50.0, 105.0));
        let (p, moved) = snap_to_guides(Point::new(50.0, 50.0), &g, o, 1.0);
        assert!(!moved && p == Point::new(50.0, 50.0));
    }
}
