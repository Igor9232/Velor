//! Split planning for dense tiles and previews.
//!
//! One [`PageContent::cost_grid`] walk fills a grid of estimated path
//! segments over the target; a summed-area table over it answers "how many
//! segments in this rectangle" in O(1), so the recursive halving that used
//! to call [`PageContent::preflight`] at every level (one walk of the display
//! list per level) now walks the content once.
//!
//! [`PageContent::cost_grid`]: pdfrust_core::PageContent::cost_grid
//! [`PageContent::preflight`]: pdfrust_core::PageContent::preflight

use pdfrust_core::CostGrid;

/// Pieces whose longer edge is below `2 * MIN_PIECE` are not split further.
pub(crate) const MIN_PIECE: u32 = 16;
/// Largest edge of one Vello render target (Vello 0.12 does not render
/// targets above 256 bins ≈ 4096 px, vello#680).
pub(crate) const MAX_RENDER_PX: u32 = 4096;
/// Longest edge of the cost grid, in cells (bounds the grid walk's memory and
/// the table size; cells grow beyond 16 px for targets above 2048 px).
const MAX_GRID_EDGE: u32 = 128;

/// A piece of a target in target pixels: `(x0, y0, x1, y1)`.
pub(crate) type PxRect = (u32, u32, u32, u32);

/// Edge length in pixels of the cost grid cells for a `w × h` target: a
/// multiple of 16 (Vello's tile size), so that cell edges are valid piece
/// edges.
pub(crate) fn grid_cell(w: u32, h: u32) -> u32 {
    16 * w.max(h).div_ceil(16 * MAX_GRID_EDGE).max(1)
}

/// Summed-area table over a [`CostGrid`] whose cells are `cell` pixels wide,
/// covering a `width × height` target from its top-left corner.
pub(crate) struct Sat {
    cols: usize,
    rows: usize,
    cell: u32,
    width: u32,
    height: u32,
    /// `(cols + 1) × (rows + 1)` prefix sums, row-major.
    sums: Vec<f64>,
}

impl Sat {
    pub fn new(grid: &CostGrid, cell: u32, width: u32, height: u32) -> Self {
        let (cols, rows) = (grid.cols as usize, grid.rows as usize);
        let stride = cols + 1;
        let mut sums = vec![0.0f64; stride * (rows + 1)];
        for r in 0..rows {
            let mut row = 0.0f64;
            for c in 0..cols {
                row += grid.segments.get(r * cols + c).copied().unwrap_or(0.0).max(0.0) as f64;
                sums[(r + 1) * stride + c + 1] = sums[r * stride + c + 1] + row;
            }
        }
        Self { cols, rows, cell, width, height, sums }
    }

    #[cfg(test)]
    pub fn total(&self) -> f64 {
        self.sums[self.rows * (self.cols + 1) + self.cols]
    }

    /// Cell boundary index of pixel coordinate `v` along an axis of `len`
    /// pixels and `n` cells. Rounds to the nearest boundary, so that the two
    /// halves of a split always add up to the whole.
    fn edge(v: u32, len: u32, cell: u32, n: usize) -> usize {
        if v >= len {
            n
        } else {
            (((v + cell / 2) / cell) as usize).min(n)
        }
    }

    /// Estimated segments inside the pixel rectangle `r`.
    pub fn sum(&self, (x0, y0, x1, y1): PxRect) -> f64 {
        let c0 = Self::edge(x0, self.width, self.cell, self.cols);
        let c1 = Self::edge(x1, self.width, self.cell, self.cols);
        let r0 = Self::edge(y0, self.height, self.cell, self.rows);
        let r1 = Self::edge(y1, self.height, self.cell, self.rows);
        if c1 <= c0 || r1 <= r0 {
            return 0.0;
        }
        let s = self.cols + 1;
        (self.sums[r1 * s + c1] - self.sums[r0 * s + c1] - self.sums[r1 * s + c0] + self.sums[r0 * s + c0]).max(0.0)
    }
}

/// The two halves of `r` along its longer side, cut on a multiple of 16 px
/// (relative to the target origin, as `r`'s own edges are).
pub(crate) fn halves((x0, y0, x1, y1): PxRect) -> [PxRect; 2] {
    let (w, h) = (x1 - x0, y1 - y0);
    if w >= h {
        let mx = x0 + (w / 2) / 16 * 16;
        [(x0, y0, mx, y1), (mx, y0, x1, y1)]
    } else {
        let my = y0 + (h / 2) / 16 * 16;
        [(x0, y0, x1, my), (x0, my, x1, y1)]
    }
}

pub(crate) fn splittable((x0, y0, x1, y1): PxRect) -> bool {
    (x1 - x0).max(y1 - y0) >= 2 * MIN_PIECE
}

/// Cut `r` into pieces by halving while a piece is larger than one Vello
/// render allows or `heavy(estimated segments, pixels)` says so. The pieces
/// tile `r` exactly, in a deterministic order.
pub(crate) fn plan(sat: &Sat, r: PxRect, heavy: &dyn Fn(f64, u64) -> bool, out: &mut Vec<PxRect>) {
    let (w, h) = (r.2 - r.0, r.3 - r.1);
    let too_large = w > MAX_RENDER_PX || h > MAX_RENDER_PX;
    if splittable(r) && (too_large || heavy(sat.sum(r), w as u64 * h as u64)) {
        for half in halves(r) {
            plan(sat, half, heavy, out);
        }
    } else {
        out.push(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(cols: u32, rows: u32, f: impl Fn(u32, u32) -> f32) -> CostGrid {
        let mut segments = Vec::new();
        for r in 0..rows {
            for c in 0..cols {
                segments.push(f(c, r));
            }
        }
        CostGrid { cols, rows, segments }
    }

    /// Every pixel of the target is covered by exactly one piece, and every
    /// interior piece edge lies on a multiple of 16 px.
    fn check_tiling(pieces: &[PxRect], w: u32, h: u32) {
        let mut cover = vec![0u8; (w * h) as usize];
        for &(x0, y0, x1, y1) in pieces {
            assert!(x0 < x1 && y0 < y1 && x1 <= w && y1 <= h, "bad piece {:?}", (x0, y0, x1, y1));
            for (v, len) in [(x0, w), (x1, w), (y0, h), (y1, h)] {
                assert!(v == len || v % 16 == 0, "edge {v} of {:?} not on 16 px", (x0, y0, x1, y1));
            }
            assert!(x1 - x0 <= MAX_RENDER_PX && y1 - y0 <= MAX_RENDER_PX);
            for y in y0..y1 {
                for x in x0..x1 {
                    cover[(y * w + x) as usize] += 1;
                }
            }
        }
        assert!(cover.iter().all(|&c| c == 1), "pieces overlap or leave gaps");
    }

    #[test]
    fn sat_sums_match_brute_force() {
        let g = grid(7, 5, |c, r| (c * 3 + r * 5 % 7) as f32);
        let sat = Sat::new(&g, 16, 7 * 16 - 5, 5 * 16);
        let brute = |c0: u32, r0: u32, c1: u32, r1: u32| -> f64 {
            let mut s = 0.0;
            for r in r0..r1 {
                for c in c0..c1 {
                    s += g.segments[(r * 7 + c) as usize] as f64;
                }
            }
            s
        };
        assert_eq!(sat.total(), brute(0, 0, 7, 5));
        for (c0, r0, c1, r1) in [(0, 0, 3, 2), (2, 1, 7, 5), (6, 4, 7, 5), (1, 1, 1, 3)] {
            let x1 = if c1 == 7 { 7 * 16 - 5 } else { c1 * 16 };
            assert_eq!(sat.sum((c0 * 16, r0 * 16, x1, r1 * 16)), brute(c0, r0, c1, r1));
        }
        // Halves always add up to the whole, also with cells wider than 16 px.
        let sat = Sat::new(&g, 48, 7 * 48, 5 * 48);
        let r = (16, 32, 7 * 48, 5 * 48 - 16);
        let [a, b] = halves(r);
        assert!((sat.sum(a) + sat.sum(b) - sat.sum(r)).abs() < 1e-9);
    }

    #[test]
    fn plan_tiles_the_target_exactly() {
        // A dense blob in one corner, sparse elsewhere, odd target size.
        for &(w, h) in &[(1024u32, 1024u32), (512, 359), (396, 512), (1000, 70), (5000, 300), (17, 9)] {
            let cell = grid_cell(w, h);
            let (cols, rows) = (w.div_ceil(cell), h.div_ceil(cell));
            let g = grid(cols, rows, |c, r| if c < cols / 3 && r < rows / 2 { 4000.0 } else { 10.0 });
            let sat = Sat::new(&g, cell, w, h);
            let heavy = |segs: f64, _px: u64| segs > 50_000.0;
            let mut pieces = Vec::new();
            plan(&sat, (0, 0, w, h), &heavy, &mut pieces);
            check_tiling(&pieces, w, h);
            for &p in &pieces {
                assert!(!heavy(sat.sum(p), 0) || !splittable(p), "piece {p:?} still heavy");
            }
            if w >= 512 && h >= 300 {
                assert!(pieces.len() > 2, "{w}x{h}: {pieces:?}");
            }
        }
    }

    #[test]
    fn plan_keeps_light_targets_whole_and_splits_huge_ones() {
        let g = grid(4, 4, |_, _| 1.0);
        let sat = Sat::new(&g, 16, 64, 64);
        let mut pieces = Vec::new();
        plan(&sat, (0, 0, 64, 64), &|_, _| false, &mut pieces);
        assert_eq!(pieces, vec![(0, 0, 64, 64)]);
        // Larger than one Vello render: split even when light.
        let (w, h) = (8192, 1000);
        let cell = grid_cell(w, h);
        assert_eq!(cell % 16, 0);
        let g = grid(w.div_ceil(cell), h.div_ceil(cell), |_, _| 0.0);
        let sat = Sat::new(&g, cell, w, h);
        pieces.clear();
        plan(&sat, (0, 0, w, h), &|_, _| false, &mut pieces);
        check_tiling(&pieces, w, h);
        assert_eq!(pieces.len(), 2);
    }
}
