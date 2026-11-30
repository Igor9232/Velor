//! Compact path storage: f32 points and one byte per verb (about a third of
//! a `kurbo::BezPath`). The verbs and points of all paths of a display list
//! live in two list-wide arrays ([`PathArena`]); a path is a small `Copy`
//! handle into them ([`CompactPath`]) with what encoding and cost estimates
//! need to know about it (its segment counts and enclosed area) computed
//! once, when it is recorded. Paths reach Vello through `kurbo::Shape` on a
//! borrowed view ([`PathView`]) without converting back to a `BezPath`.

use pdfrust_core::kurbo::{self, BezPath, PathEl, Point, Rect};

const MOVE: u8 = 0;
const LINE: u8 = 1;
const QUAD: u8 = 2;
const CUBIC: u8 = 3;
const CLOSE: u8 = 4;

/// The verbs and points of every path of one display list.
#[derive(Default)]
pub(crate) struct PathArena {
    verbs: Vec<u8>,
    pts: Vec<[f32; 2]>,
}

/// A path stored in a [`PathArena`].
#[derive(Clone, Copy)]
pub(crate) struct CompactPath {
    verb_start: u32,
    verb_len: u32,
    pt_start: u32,
    pt_len: u32,
    /// Lines (and closes), curves.
    lines: u32,
    curves: u32,
    /// `lod::enclosed_area` of the (f32) path, for paths of at least
    /// `lod::MIN_FILL_ELEMENTS` elements; 0 otherwise (never used).
    area: f64,
}

/// A position in a [`PathArena`] to truncate back to.
#[derive(Clone, Copy)]
pub(crate) struct Mark(usize, usize);

impl PathArena {
    /// Store a path.
    pub(crate) fn push(&mut self, els: impl Iterator<Item = PathEl>) -> CompactPath {
        let (verb_start, pt_start) = (self.verbs.len(), self.pts.len());
        let (mut lines, mut curves) = (0u32, 0u32);
        for el in els {
            match &el {
                PathEl::MoveTo(a) => {
                    self.verbs.push(MOVE);
                    self.pts.push(f32s(a));
                }
                PathEl::LineTo(a) => {
                    self.verbs.push(LINE);
                    self.pts.push(f32s(a));
                    lines += 1;
                }
                PathEl::QuadTo(a, b) => {
                    self.verbs.push(QUAD);
                    self.pts.extend([f32s(a), f32s(b)]);
                    curves += 1;
                }
                PathEl::CurveTo(a, b, c) => {
                    self.verbs.push(CUBIC);
                    self.pts.extend([f32s(a), f32s(b), f32s(c)]);
                    curves += 1;
                }
                PathEl::ClosePath => {
                    self.verbs.push(CLOSE);
                    lines += 1;
                }
            }
        }
        let mut path = CompactPath {
            verb_start: verb_start as u32,
            verb_len: (self.verbs.len() - verb_start) as u32,
            pt_start: pt_start as u32,
            pt_len: (self.pts.len() - pt_start) as u32,
            lines,
            curves,
            area: 0.0,
        };
        if path.len() >= crate::lod::MIN_FILL_ELEMENTS {
            path.area = crate::lod::enclosed_area(self.get(&path).iter());
        }
        path
    }

    /// Store a `BezPath`.
    pub(crate) fn push_bez(&mut self, p: &BezPath) -> CompactPath {
        self.push(p.elements().iter().copied())
    }

    /// Whether `p` (a handle that may be stale: its range is checked) holds
    /// exactly what storing `els` would store.
    pub(crate) fn holds(&self, p: &CompactPath, els: &[PathEl]) -> bool {
        let (v, n) = (p.verb_start as usize, p.verb_len as usize);
        let (q, m) = (p.pt_start as usize, p.pt_len as usize);
        if v + n > self.verbs.len() || q + m > self.pts.len() || n != els.len() {
            return false;
        }
        let (verbs, pts) = (&self.verbs[v..v + n], &self.pts[q..q + m]);
        let mut k = 0;
        let mut pt = |a: &Point| {
            let same = pts.get(k) == Some(&f32s(a));
            k += 1;
            same
        };
        let same = els.iter().zip(verbs).all(|(el, &verb)| match el {
            PathEl::MoveTo(a) => verb == MOVE && pt(a),
            PathEl::LineTo(a) => verb == LINE && pt(a),
            PathEl::QuadTo(a, b) => verb == QUAD && pt(a) && pt(b),
            PathEl::CurveTo(a, b, c) => verb == CUBIC && pt(a) && pt(b) && pt(c),
            PathEl::ClosePath => verb == CLOSE,
        });
        same && k == m
    }

    /// Room for `verbs` more verbs and `pts` more points.
    pub(crate) fn reserve(&mut self, verbs: usize, pts: usize) {
        self.verbs.reserve(verbs);
        self.pts.reserve(pts);
    }

    pub(crate) fn mark(&self) -> Mark {
        Mark(self.verbs.len(), self.pts.len())
    }

    /// Forget every path stored after `m`.
    pub(crate) fn truncate(&mut self, m: Mark) {
        self.verbs.truncate(m.0);
        self.pts.truncate(m.1);
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.verbs.shrink_to_fit();
        self.pts.shrink_to_fit();
    }

    /// Heap bytes held.
    pub(crate) fn bytes(&self) -> usize {
        self.verbs.capacity() + self.pts.capacity() * 8
    }

    #[inline]
    pub(crate) fn get(&self, p: &CompactPath) -> PathView<'_> {
        let (v, n) = (p.verb_start as usize, p.verb_len as usize);
        let (q, m) = (p.pt_start as usize, p.pt_len as usize);
        PathView { verbs: &self.verbs[v..v + n], pts: &self.pts[q..q + m] }
    }
}

#[inline]
fn f32s(q: &Point) -> [f32; 2] {
    [q.x as f32, q.y as f32]
}

impl CompactPath {
    /// Number of path elements (moves, segments and closes).
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.verb_len as usize
    }

    /// Number of (line, curve) segments; closes count as lines.
    #[inline]
    pub(crate) fn segment_counts(&self) -> (u64, u64) {
        (self.lines as u64, self.curves as u64)
    }

    /// `lod::enclosed_area` of the path, precomputed for paths of at least
    /// `lod::MIN_FILL_ELEMENTS` elements (the only ones it is asked for).
    #[inline]
    pub(crate) fn enclosed_area(&self) -> f64 {
        debug_assert!(self.len() >= crate::lod::MIN_FILL_ELEMENTS);
        self.area
    }
}

/// A path borrowed from its arena.
#[derive(Clone, Copy)]
pub(crate) struct PathView<'a> {
    verbs: &'a [u8],
    pts: &'a [[f32; 2]],
}

impl<'a> PathView<'a> {
    pub(crate) fn iter(&self) -> CompactIter<'a> {
        CompactIter { verbs: self.verbs, pts: self.pts, verb: 0, pt: 0 }
    }

    /// Control-point bounding box.
    pub(crate) fn bounds(&self) -> Rect {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for p in self.pts {
            x0 = x0.min(p[0]);
            y0 = y0.min(p[1]);
            x1 = x1.max(p[0]);
            y1 = y1.max(p[1]);
        }
        if x0 > x1 {
            return crate::list::EMPTY;
        }
        Rect::new(x0 as f64, y0 as f64, x1 as f64, y1 as f64)
    }

    pub(crate) fn to_bez(&self) -> BezPath {
        BezPath::from_vec(self.iter().collect())
    }
}

pub(crate) struct CompactIter<'a> {
    verbs: &'a [u8],
    pts: &'a [[f32; 2]],
    verb: usize,
    pt: usize,
}

impl Iterator for CompactIter<'_> {
    type Item = PathEl;

    #[inline]
    fn next(&mut self) -> Option<PathEl> {
        let v = *self.verbs.get(self.verb)?;
        self.verb += 1;
        let pts = self.pts;
        let p = |i: usize| {
            let q = pts[i];
            Point::new(q[0] as f64, q[1] as f64)
        };
        let i = self.pt;
        Some(match v {
            MOVE => {
                self.pt += 1;
                PathEl::MoveTo(p(i))
            }
            LINE => {
                self.pt += 1;
                PathEl::LineTo(p(i))
            }
            QUAD => {
                self.pt += 2;
                PathEl::QuadTo(p(i), p(i + 1))
            }
            CUBIC => {
                self.pt += 3;
                PathEl::CurveTo(p(i), p(i + 1), p(i + 2))
            }
            _ => PathEl::ClosePath,
        })
    }
}

impl<'a> kurbo::Shape for PathView<'a> {
    type PathElementsIter<'iter>
        = CompactIter<'a>
    where
        Self: 'iter;

    fn path_elements(&self, _tolerance: f64) -> CompactIter<'a> {
        self.iter()
    }

    fn area(&self) -> f64 {
        self.to_bez().area()
    }

    fn perimeter(&self, accuracy: f64) -> f64 {
        self.to_bez().perimeter(accuracy)
    }

    fn winding(&self, pt: Point) -> i32 {
        self.to_bez().winding(pt)
    }

    fn bounding_box(&self) -> Rect {
        self.bounds()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut p = BezPath::new();
        p.move_to((1.0, 2.0));
        p.line_to((3.0, 4.0));
        p.quad_to((5.0, 6.0), (7.0, 8.0));
        p.curve_to((9.0, 10.0), (11.0, 12.0), (13.0, 14.0));
        p.close_path();
        let mut arena = PathArena::default();
        // Another path before and after: views see only their own.
        let mut q = BezPath::new();
        q.move_to((-50.0, -50.0));
        q.line_to((100.0, 100.0));
        arena.push_bez(&q);
        let c = arena.push_bez(&p);
        arena.push_bez(&q);
        assert_eq!(arena.get(&c).to_bez(), p);
        assert_eq!(c.len(), 5);
        assert_eq!(arena.get(&c).bounds(), Rect::new(1.0, 2.0, 13.0, 14.0));
        // Lines + closes, curves.
        assert_eq!(c.segment_counts(), (2, 2));
        // Truncating forgets the paths stored after the mark.
        let m = arena.mark();
        arena.push_bez(&p);
        arena.truncate(m);
        assert_eq!(arena.mark().0, m.0);
        assert_eq!(arena.get(&c).to_bez(), p);
    }

    #[test]
    fn holds_checks_range_and_content() {
        let mut p = BezPath::new();
        p.move_to((1.0, 2.0));
        p.line_to((3.0, 4.0));
        p.close_path();
        let mut arena = PathArena::default();
        let h = arena.push_bez(&p);
        assert!(arena.holds(&h, p.elements()));
        let mut q = p.clone();
        q.line_to((5.0, 6.0));
        assert!(!arena.holds(&h, q.elements()));
        let mut r = BezPath::new();
        r.move_to((1.0, 2.0));
        r.line_to((3.0, 4.5));
        r.close_path();
        assert!(!arena.holds(&h, r.elements()));
        // A stale handle (its data truncated away) never matches.
        arena.truncate(Mark(0, 0));
        assert!(!arena.holds(&h, p.elements()));
    }

    #[test]
    fn precomputed_area_matches() {
        let mut p = BezPath::new();
        p.move_to((0.1, 0.2));
        for k in 0..9 {
            let a = k as f64 * 0.7;
            p.line_to((a.cos() * 3.3 + 0.1, a.sin() * 2.9 + 0.2));
        }
        p.close_path();
        let mut arena = PathArena::default();
        let c = arena.push_bez(&p);
        assert!(c.len() >= crate::lod::MIN_FILL_ELEMENTS);
        assert_eq!(c.enclosed_area().to_bits(), crate::lod::enclosed_area(arena.get(&c).iter()).to_bits());
    }
}
