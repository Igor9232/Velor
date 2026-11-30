//! Pure layout logic: cutting a bitmap into tiles the engine accepts,
//! merging their results, putting loose words into lines, and evening out
//! the heights of a line's words.

use crate::geom::{add, dot, len, scale, sub, Line, Word};

/// One tile of a bitmap that is too large for the engine in one piece.
/// Neighbouring tiles overlap; `core` (`[x0, y0, x1, y1]`, bitmap
/// coordinates) is the part this tile is responsible for: the cores of all
/// tiles partition the bitmap, each boundary in the middle of an overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub core: [u32; 4],
}

/// (start, length, core start, core end) of the pieces of one axis.
fn spans(total: u32, max: u32, overlap: u32) -> Vec<(u32, u32, u32, u32)> {
    let max = max.max(1);
    if total <= max {
        return vec![(0, total, 0, total)];
    }
    let overlap = overlap.min(max / 2);
    let step = (max - overlap).max(1);
    let n = (total - overlap).div_ceil(step).max(2);
    // Starts spread evenly from 0 to total - max (overlaps equal, >= `overlap`).
    let starts: Vec<u32> = (0..n).map(|i| ((total - max) as u64 * i as u64 / (n - 1) as u64) as u32).collect();
    (0..n as usize)
        .map(|i| {
            let s = starts[i];
            let c0 = if i == 0 { 0 } else { (s + starts[i - 1] + max) / 2 };
            let c1 = if i + 1 == n as usize { total } else { (starts[i + 1] + s + max) / 2 };
            (s, max, c0, c1)
        })
        .collect()
}

/// The tiles of a `width x height` bitmap for an engine that takes at most
/// `max_dim` pixels per side, neighbours overlapping by at least `overlap`
/// pixels (at most half a tile). One tile when the bitmap fits.
pub fn plan_tiles(width: u32, height: u32, max_dim: u32, overlap: u32) -> Vec<Tile> {
    let xs = spans(width, max_dim, overlap);
    let ys = spans(height, max_dim, overlap);
    let mut out = Vec::with_capacity(xs.len() * ys.len());
    for &(y, h, cy0, cy1) in &ys {
        for &(x, w, cx0, cx1) in &xs {
            out.push(Tile { x, y, width: w, height: h, core: [cx0, cy0, cx1, cy1] });
        }
    }
    out
}

/// Merge the results of the tiles (lines in whole-bitmap coordinates): a
/// word is kept from the tile whose core holds its centre, so a word in an
/// overlap is taken once, from the tile that sees it whole (the overlap
/// must exceed half the widest word). One tile: its lines as they are; more:
/// the kept words are put into lines again ([`assemble_lines`]).
pub fn merge_tiles(results: Vec<(Tile, Vec<Line>)>) -> Vec<Line> {
    if results.len() == 1 {
        return results.into_iter().next().map(|(_, l)| l).unwrap_or_default();
    }
    let mut words = Vec::new();
    for (tile, lines) in results {
        let c = tile.core.map(|v| v as f32);
        for w in lines.into_iter().flat_map(|l| l.words) {
            let [x, y] = w.center();
            if x >= c[0] && x < c[2] && y >= c[1] && y < c[3] {
                words.push(w);
            }
        }
    }
    assemble_lines(words)
}

/// Put loose words into lines and the lines into reading order.
///
/// Left to right, a word joins the line whose last word overlaps it
/// vertically by at least half the smaller height and ends at most 2.5 line
/// heights before it (further is another column); otherwise it starts a
/// line. Lines are ordered top to bottom (lines side by side: left first).
pub fn assemble_lines(mut words: Vec<Word>) -> Vec<Line> {
    words.retain(|w| !w.text.trim().is_empty());
    words.sort_by(|a, b| a.bbox()[0].total_cmp(&b.bbox()[0]));
    let mut lines: Vec<Line> = Vec::new();
    for w in words {
        let wb = w.bbox();
        let wh = (wb[3] - wb[1]).max(1e-3);
        let mut best: Option<(usize, f32)> = None;
        for (i, line) in lines.iter().enumerate() {
            let last = line.words.last().expect("lines are never empty").bbox();
            let lh = (last[3] - last[1]).max(1e-3);
            let overlap = wb[3].min(last[3]) - wb[1].max(last[1]);
            let gap = wb[0] - last[2];
            if overlap >= 0.5 * wh.min(lh) && gap <= 2.5 * wh.max(lh) {
                let score = overlap / wh.max(lh);
                if best.is_none_or(|(_, s)| score > s) {
                    best = Some((i, score));
                }
            }
        }
        match best {
            Some((i, _)) => lines[i].words.push(w),
            None => lines.push(Line::new(vec![w])),
        }
    }
    lines.sort_by(|a, b| {
        let (ab, bb) = (a.bbox(), b.bbox());
        let side_by_side = ab[3].min(bb[3]) - ab[1].max(bb[1]) > 0.5 * (ab[3] - ab[1]).min(bb[3] - bb[1]);
        if side_by_side {
            ab[0].total_cmp(&bb[0])
        } else {
            ab[1].total_cmp(&bb[1])
        }
    });
    lines
}

/// Give every word of `line` the line's full height (the union of its
/// words' extents across the baseline direction of the first word), so
/// highlights and the text layer have one height per line rather than one
/// per word ("acme" and "Typography" alike).
pub fn unify_line_heights(line: &mut Line) {
    let Some(first) = line.words.first() else { return };
    let q = first.quad;
    let along = sub(q[1], q[0]);
    let l = len(along);
    if !(l > 0.0) {
        return;
    }
    let u = scale(along, 1.0 / l);
    // Down, perpendicular to the baseline.
    let v = [-u[1], u[0]];
    let o = q[0];
    let (mut top, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY);
    for w in &line.words {
        top = top.min(dot(sub(w.quad[0], o), v)).min(dot(sub(w.quad[1], o), v));
        bottom = bottom.max(dot(sub(w.quad[2], o), v)).max(dot(sub(w.quad[3], o), v));
    }
    if !(top.is_finite() && bottom.is_finite() && bottom > top) {
        return;
    }
    for w in &mut line.words {
        let move_to = |p: [f32; 2], t: f32| add(p, scale(v, t - dot(sub(p, o), v)));
        w.quad = [move_to(w.quad[0], top), move_to(w.quad[1], top), move_to(w.quad[2], bottom), move_to(w.quad[3], bottom)];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_tile_when_it_fits() {
        assert_eq!(plan_tiles(800, 600, 10000, 512), vec![Tile { x: 0, y: 0, width: 800, height: 600, core: [0, 0, 800, 600] }]);
    }

    #[test]
    fn tiles_cover_and_partition() {
        let (w, h, max, ov) = (25_000, 9_000, 10_000, 512);
        let tiles = plan_tiles(w, h, max, ov);
        assert_eq!(tiles.len(), 3);
        for t in &tiles {
            assert!(t.width <= max && t.height <= max);
            assert!(t.x + t.width <= w && t.y + t.height <= h);
            // The core lies inside the tile, at least overlap/2 from an inner edge.
            assert!(t.core[0] >= t.x && t.core[2] <= t.x + t.width);
            if t.core[0] > 0 {
                assert!(t.core[0] - t.x >= ov / 2);
            }
            if t.core[2] < w {
                assert!(t.x + t.width - t.core[2] >= ov / 2);
            }
        }
        // Cores partition the width: each starts where the previous ends.
        assert_eq!(tiles[0].core[0], 0);
        for p in tiles.windows(2) {
            assert_eq!(p[0].core[2], p[1].core[0]);
            assert!(p[0].x + p[0].width >= p[1].x + ov, "overlap");
        }
        assert_eq!(tiles.last().unwrap().core[2], w);
        // Both axes.
        let grid = plan_tiles(15_000, 15_000, 10_000, 512);
        assert_eq!(grid.len(), 4);
        let area: u64 = grid.iter().map(|t| (t.core[2] - t.core[0]) as u64 * (t.core[3] - t.core[1]) as u64).sum();
        assert_eq!(area, 15_000 * 15_000);
    }

    #[test]
    fn overlap_is_at_most_half_a_tile() {
        let tiles = plan_tiles(300, 10, 100, 1000);
        assert!(tiles.len() >= 3);
        assert!(tiles.windows(2).all(|p| p[1].x > p[0].x));
    }

    #[test]
    fn merge_keeps_each_word_once() {
        let tiles = plan_tiles(2000, 100, 1200, 400);
        assert_eq!(tiles.len(), 2);
        let boundary = tiles[0].core[2] as f32;
        // "middle" lies in the overlap: both tiles see it.
        let middle = Word::new("middle", [boundary - 50.0, 10.0, boundary + 30.0, 30.0]);
        let left = Word::new("left", [boundary - 120.0, 10.0, boundary - 60.0, 30.0]);
        let right = Word::new("right", [boundary + 60.0, 12.0, boundary + 120.0, 31.0]);
        let far = Word::new("far", [1800.0, 12.0, 1880.0, 31.0]);
        let a = Line::new(vec![left.clone(), middle.clone()]);
        let b = Line::new(vec![middle.clone(), right.clone(), far.clone()]);
        let merged = merge_tiles(vec![(tiles[0], vec![a]), (tiles[1], vec![b])]);
        let texts: Vec<String> = merged.iter().map(Line::text).collect();
        // "far" is too far from "right" for one line (another column).
        assert_eq!(texts, vec!["left middle right", "far"]);
    }

    #[test]
    fn words_into_lines_in_reading_order() {
        let words = vec![
            Word::new("world", [70.0, 11.0, 120.0, 29.0]),
            Word::new("second", [10.0, 50.0, 80.0, 70.0]),
            Word::new("hello", [10.0, 10.0, 60.0, 30.0]),
            Word::new("line", [90.0, 52.0, 130.0, 69.0]),
            Word::new("column", [400.0, 10.0, 470.0, 30.0]),
            Word::new("   ", [0.0, 0.0, 1.0, 1.0]),
        ];
        let lines = assemble_lines(words);
        let texts: Vec<String> = lines.iter().map(Line::text).collect();
        assert_eq!(texts, vec!["hello world", "column", "second line"]);
    }

    #[test]
    fn line_heights_are_unified() {
        let mut line = Line::new(vec![Word::new("acme", [0.0, 14.0, 40.0, 30.0]), Word::new("Typo", [50.0, 8.0, 90.0, 34.0])]);
        unify_line_heights(&mut line);
        for w in &line.words {
            let b = w.bbox();
            assert!((b[1] - 8.0).abs() < 1e-4 && (b[3] - 34.0).abs() < 1e-4, "{b:?}");
        }
        assert_eq!(line.words[0].bbox()[0], 0.0);
        assert_eq!(line.words[1].bbox()[2], 90.0);
        // Turned text: the extents are taken across its own baseline.
        let t = hayro_interpret::kurbo::Affine::rotate(0.1);
        let mut turned = line.clone();
        for w in &mut turned.words {
            w.quad = crate::geom::map_quad(&w.quad, t);
        }
        let before = turned.clone();
        unify_line_heights(&mut turned);
        for (a, b) in before.words.iter().zip(&turned.words) {
            for (p, q) in a.quad.iter().zip(&b.quad) {
                assert!((p[0] - q[0]).abs() < 1e-3 && (p[1] - q[1]).abs() < 1e-3);
            }
        }
    }
}
