//! Imposition: which pages are printed in which order, and where each one
//! goes on which sheet side — page sets (odd, even, reversed), n-up sheets,
//! booklets, posters, and the order of copies. All of it is pure geometry
//! (inches, from the corner of the printable area) so it is tested here
//! without a printer; `job.rs` turns the cells into placements.

use pdfrust_core::kurbo::Rect;

use super::layout::{Layout, Order, PageSet, Paper, Sides, Source};

/// Space between the cells of an n-up sheet or the two halves of a booklet
/// side, inches (about 4 mm).
pub const GUTTER_IN: f64 = 0.16;

/// The pages of the chosen range that are printed: `pages` are 0-based in
/// print order; odd and even refer to page numbers (page 1 is odd).
pub fn select_pages(pages: &[usize], set: PageSet, reverse: bool) -> Vec<usize> {
    let mut out: Vec<usize> = pages
        .iter()
        .copied()
        .filter(|&p| match set {
            PageSet::All => true,
            PageSet::Odd => p % 2 == 0,
            PageSet::Even => p % 2 == 1,
        })
        .collect();
    if reverse {
        out.reverse();
    }
    out
}

/// The cells of an n-up sheet: `cols x rows` on the printable area, which is
/// turned a quarter (landscape use of portrait paper) when `turned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    pub cols: u32,
    pub rows: u32,
    pub turned: bool,
}

/// The grid for `n` pages per sheet that shows pages of `page_in` (inches,
/// upright) largest on a printable area of `area_in`. Ties keep the paper
/// as it is.
pub fn grid(n: u8, page_in: (f64, f64), area_in: (f64, f64)) -> Grid {
    let (a, b) = match n {
        0..=2 => (2, 1),
        3..=4 => (2, 2),
        5..=6 => (3, 2),
        7..=9 => (3, 3),
        _ => (4, 4),
    };
    let mut best = (Grid { cols: a, rows: b, turned: false }, f64::MIN);
    for turned in [false, true] {
        let (w, h) = if turned { (area_in.1, area_in.0) } else { area_in };
        for (cols, rows) in [(a, b), (b, a)] {
            let (cw, ch) = cell_size(w, h, cols, rows);
            // Pages may turn inside their cell (as on a single sheet).
            let up = (cw / page_in.0).min(ch / page_in.1);
            let side = (cw / page_in.1).min(ch / page_in.0);
            let s = up.max(side * 0.999);
            if s > best.1 * 1.0001 {
                best = (Grid { cols, rows, turned }, s);
            }
        }
    }
    best.0
}

fn cell_size(w: f64, h: f64, cols: u32, rows: u32) -> (f64, f64) {
    let gw = GUTTER_IN.min(w / cols as f64 / 4.0);
    let gh = GUTTER_IN.min(h / rows as f64 / 4.0);
    ((w - gw * (cols - 1) as f64) / cols as f64, (h - gh * (rows - 1) as f64) / rows as f64)
}

/// Column and row of slot `i` of a grid in `order`.
pub fn slot(g: &Grid, order: Order, i: u32) -> (u32, u32) {
    let (c, r) = match order {
        Order::Horizontal | Order::HorizontalReversed => (i % g.cols, i / g.cols),
        Order::Vertical | Order::VerticalReversed => (i / g.rows, i % g.rows),
    };
    match order {
        Order::HorizontalReversed | Order::VerticalReversed => (g.cols - 1 - c, r),
        _ => (c, r),
    }
}

/// Cell `(col, row)` of a grid, in the grid's own (possibly turned) frame:
/// inches on a `w x h` area.
fn cell_rect(w: f64, h: f64, cols: u32, rows: u32, (c, r): (u32, u32)) -> Rect {
    let (cw, ch) = cell_size(w, h, cols, rows);
    let gw = if cols > 1 { (w - cw * cols as f64) / (cols - 1) as f64 } else { 0.0 };
    let gh = if rows > 1 { (h - ch * rows as f64) / (rows - 1) as f64 } else { 0.0 };
    let x = c as f64 * (cw + gw);
    let y = r as f64 * (ch + gh);
    Rect::new(x, y, x + cw, y + ch)
}

/// Where a page goes inside a cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Align {
    Centre,
    /// Against the cell's right edge (left page of a booklet: at the fold).
    Right,
    /// Against the left edge (right page of a booklet).
    Left,
}

/// One page in one cell of a sheet side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    /// Position in the list of printed pages.
    pub index: usize,
    pub source: Source,
    /// Quarter turns counter-clockwise.
    pub quarter: u8,
    /// The turned page's box, inches from the printable area's corner.
    pub frame: Rect,
    /// What of it is printed (inches; the printable area cuts it further).
    pub clip: Rect,
    /// A thin frame around the page.
    pub border: bool,
}

/// Fit `s` into `cell` of the area as the grid has it (`turned`: the grid's
/// frame is the printable area turned a quarter counter-clockwise, its
/// width `area_in.1`), turning the page too if `auto_rotate` makes it larger.
fn fit_in_cell(s: &Source, cell: Rect, align: Align, turned: bool, area_in: (f64, f64), auto_rotate: bool) -> (u8, Rect, Rect) {
    let (w, h) = s.size_pt();
    let (w, h) = (w / 72.0, h / 72.0);
    let up = (cell.width() / w).min(cell.height() / h);
    let side = (cell.width() / h).min(cell.height() / w);
    let page_q = (auto_rotate && side > up * 1.0001) as u8;
    let (pw, ph, k) = if page_q == 1 { (h, w, side) } else { (w, h, up) };
    let (fw, fh) = (pw * k, ph * k);
    let x = match align {
        Align::Centre => cell.x0 + (cell.width() - fw) / 2.0,
        Align::Right => cell.x1 - fw,
        Align::Left => cell.x0,
    };
    let y = cell.y0 + (cell.height() - fh) / 2.0;
    let frame = Rect::new(x, y, x + fw, y + fh);
    if !turned {
        return (page_q, frame, cell);
    }
    // Grid frame -> paper: the grid's top goes to the paper's left
    // (`layout::turn(1, ..)`), the grid's width is the area's height.
    let to_paper = |r: Rect| {
        let wv = area_in.1;
        Rect::new(r.y0, wv - r.x1, r.y1, wv - r.x0)
    };
    ((page_q + 1) % 4, to_paper(frame), to_paper(cell))
}

/// The cells of the n-up sheet showing `sources` (up to `per_sheet` pages,
/// `index0` the position of the first one).
pub fn nup_sheet(sources: &[Source], index0: usize, g: &Grid, order: Order, paper: &Paper, auto_rotate: bool, borders: bool) -> Vec<Cell> {
    let area = paper.printable_in();
    let (w, h) = if g.turned { (area.1, area.0) } else { area };
    sources
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let cell = cell_rect(w, h, g.cols, g.rows, slot(g, order, i as u32));
            let (quarter, frame, clip) = fit_in_cell(s, cell, Align::Centre, g.turned, area, auto_rotate);
            Cell { index: index0 + i, source: *s, quarter, frame, clip, border: borders }
        })
        .collect()
}

/// Booklet order: the sides (front, back, front, ...) of the folded sheets
/// for `n` pages (padded with blanks to a multiple of 4), each side's left
/// and right page as positions in the page list.
pub fn booklet_sides(n: usize) -> Vec<[Option<usize>; 2]> {
    let total = n.div_ceil(4).max(1) * 4;
    let at = |i: usize| (i < n).then_some(i);
    let mut out = Vec::with_capacity(total / 2);
    for s in 0..total / 4 {
        // Front: the last unprinted page on the left, the first on the right.
        out.push([at(total - 1 - 2 * s), at(2 * s)]);
        // Back: the next one on the left, the one before the last on the right.
        out.push([at(2 * s + 1), at(total - 2 - 2 * s)]);
    }
    out
}

/// The cells of one booklet side: two pages side by side on the paper used
/// in landscape, each against the fold.
pub fn booklet_side(pages: [Option<(usize, Source)>; 2], paper: &Paper) -> Vec<Cell> {
    let area = paper.printable_in();
    // Halves side by side across the longer side of the paper.
    let turned = area.1 > area.0;
    let (w, h) = if turned { (area.1, area.0) } else { area };
    let mut out = Vec::new();
    for (i, p) in pages.iter().enumerate() {
        let Some((index, s)) = p else { continue };
        let cell = cell_rect(w, h, 2, 1, (i as u32, 0));
        let align = if i == 0 { Align::Right } else { Align::Left };
        let (quarter, frame, clip) = fit_in_cell(s, cell, align, turned, area, false);
        out.push(Cell { index: *index, source: *s, quarter, frame, clip, border: false });
    }
    out
}

/// Which booklet sides are printed.
pub fn booklet_wanted(side: usize, sides: Sides) -> bool {
    match sides {
        Sides::Both => true,
        Sides::Front => side % 2 == 0,
        Sides::Back => side % 2 == 1,
    }
}

/// Tiles of a poster: the page `page_in` (inches, as printed) over sheets
/// whose printable area is `tile_in`, neighbours overlapping by `overlap`.
pub fn poster_tiles(page_in: (f64, f64), tile_in: (f64, f64), overlap: f64) -> (u32, u32) {
    let n = |len: f64, tile: f64| {
        let ov = overlap.clamp(0.0, tile * 0.5);
        if len <= tile + 1e-6 {
            1
        } else {
            ((len - ov) / (tile - ov) - 1e-6).ceil().max(1.0) as u32
        }
    };
    (n(page_in.0, tile_in.0), n(page_in.1, tile_in.1))
}

/// The sheets of a poster of `s` at `scale` (1 = real size), each a cell.
pub fn poster_sheets(index: usize, s: &Source, scale: f64, overlap_mm: f64, paper: &Paper, auto_rotate: bool) -> Vec<Cell> {
    let area = paper.printable_in();
    let ov = (overlap_mm / 25.4).max(0.0);
    let size = |q: u8| {
        let (w, h) = s.turned_pt(q);
        (w / 72.0 * scale, h / 72.0 * scale)
    };
    let count = |q: u8| {
        let (c, r) = poster_tiles(size(q), area, ov);
        c * r
    };
    // Turned when that needs fewer sheets.
    let q = (auto_rotate && count(1) < count(0)) as u8;
    let (w, h) = size(q);
    let (cols, rows) = poster_tiles((w, h), area, ov);
    let ov = ov.clamp(0.0, area.0.min(area.1) * 0.5);
    let (sx, sy) = (area.0 - ov, area.1 - ov);
    // The poster is centred on the tiles together.
    let ox = (cols as f64 * sx + ov - w) / 2.0;
    let oy = (rows as f64 * sy + ov - h) / 2.0;
    let mut out = Vec::new();
    for r in 0..rows {
        for c in 0..cols {
            let x = ox - c as f64 * sx;
            let y = oy - r as f64 * sy;
            out.push(Cell {
                index,
                source: *s,
                quarter: q,
                frame: Rect::new(x, y, x + w, y + h),
                clip: Rect::new(0.0, 0.0, area.0, area.1),
                border: false,
            });
        }
    }
    out
}

/// The order sheet sides go to the printer with `copies` made by the
/// program: `Some(i)` is side `i` of `sides`, `None` a blank side. With
/// `duplex` the two sides of a sheet stay together: uncollated copies
/// repeat whole sheets, and a copy never starts on the back of the
/// previous copy's last sheet.
pub fn copy_sequence(sides: usize, copies: u32, collate: bool, duplex: bool) -> Vec<Option<usize>> {
    let copies = copies.max(1) as usize;
    let mut out = Vec::new();
    if sides == 0 {
        return out;
    }
    if collate || copies == 1 {
        for c in 0..copies {
            out.extend((0..sides).map(Some));
            if duplex && sides % 2 == 1 && c + 1 < copies {
                out.push(None);
            }
        }
    } else if duplex {
        for front in (0..sides).step_by(2) {
            for _ in 0..copies {
                out.push(Some(front));
                out.push((front + 1 < sides).then_some(front + 1));
            }
        }
    } else {
        for s in 0..sides {
            out.extend(std::iter::repeat_n(Some(s), copies));
        }
    }
    out
}

/// What is printed on one side of a sheet.
#[derive(Debug, Clone, PartialEq)]
pub enum Side {
    /// One page sized by the options (placed by the job, which may switch
    /// the paper's orientation for it first).
    Single { index: usize, source: Source },
    Cells(Vec<Cell>),
}

/// The sides of the job: `sources[i]` is the i-th printed page.
pub fn plan(layout: &Layout, sources: &[Source], paper: &Paper, auto_rotate: bool) -> Vec<Side> {
    match *layout {
        Layout::Single => sources.iter().enumerate().map(|(index, s)| Side::Single { index, source: *s }).collect(),
        Layout::NUp { per_sheet, order, borders } => {
            let n = per_sheet.max(1) as usize;
            let Some(first) = sources.first() else { return Vec::new() };
            let (w, h) = first.size_pt();
            let g = grid(per_sheet, (w / 72.0, h / 72.0), paper.printable_in());
            let per = (g.cols * g.rows) as usize;
            let n = n.min(per);
            sources.chunks(n).enumerate().map(|(k, chunk)| Side::Cells(nup_sheet(chunk, k * n, &g, order, paper, auto_rotate, borders))).collect()
        }
        Layout::Booklet { sides } => booklet_sides(sources.len())
            .into_iter()
            .enumerate()
            .filter(|(i, _)| booklet_wanted(*i, sides))
            .map(|(_, pair)| Side::Cells(booklet_side(pair.map(|p| p.map(|i| (i, sources[i]))), paper)))
            .collect(),
        Layout::Poster { scale, overlap_mm, .. } => sources
            .iter()
            .enumerate()
            .flat_map(|(i, s)| poster_sheets(i, s, scale.clamp(1, 10_000) as f64 / 100.0, overlap_mm, paper, auto_rotate))
            .map(|c| Side::Cells(vec![c]))
            .collect(),
    }
}

/// Whether the sides must be printed collated whatever the user chose (a
/// booklet's sheets only make sense in order).
pub fn forces_collation(layout: &Layout) -> bool {
    matches!(layout, Layout::Booklet { .. })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::Size;

    const A4_IN: (f64, f64) = (210.0 / 25.4, 297.0 / 25.4);

    fn a4() -> Paper {
        Paper::simulated(210.0, 297.0, 100.0, 5.0)
    }

    fn a4_page() -> Source {
        Source::page(Size::new(595.0, 842.0), 1.0)
    }

    #[test]
    fn page_sets() {
        let p: Vec<usize> = (0..7).collect();
        assert_eq!(select_pages(&p, PageSet::All, false), p);
        assert_eq!(select_pages(&p, PageSet::Odd, false), vec![0, 2, 4, 6], "pages 1, 3, 5, 7");
        assert_eq!(select_pages(&p, PageSet::Even, false), vec![1, 3, 5]);
        assert_eq!(select_pages(&p, PageSet::Even, true), vec![5, 3, 1]);
        assert_eq!(select_pages(&[4, 1, 2], PageSet::Odd, false), vec![4, 2], "page numbers, not positions");
        assert!(select_pages(&[1], PageSet::Odd, false).is_empty());
    }

    #[test]
    fn nup_grids_use_the_paper_best() {
        // Portrait pages on portrait paper.
        assert_eq!(grid(2, A4_IN, A4_IN), Grid { cols: 2, rows: 1, turned: true }, "2-up: paper used in landscape");
        assert_eq!(grid(4, A4_IN, A4_IN), Grid { cols: 2, rows: 2, turned: false });
        assert_eq!(grid(6, A4_IN, A4_IN), Grid { cols: 3, rows: 2, turned: true }, "6-up: 3 x 2 on the paper used in landscape");
        assert_eq!(grid(9, A4_IN, A4_IN), Grid { cols: 3, rows: 3, turned: false });
        assert_eq!(grid(16, A4_IN, A4_IN), Grid { cols: 4, rows: 4, turned: false });
        // Landscape pages, 2-up on portrait paper: stacked, paper upright.
        let g = grid(2, (A4_IN.1, A4_IN.0), A4_IN);
        assert_eq!((g.cols * g.rows, g.turned), (2, false));
        assert_eq!((g.cols, g.rows), (1, 2));
    }

    #[test]
    fn nup_orders() {
        let g = Grid { cols: 3, rows: 2, turned: false };
        let all = |o| (0..6).map(|i| slot(&g, o, i)).collect::<Vec<_>>();
        assert_eq!(all(Order::Horizontal), vec![(0, 0), (1, 0), (2, 0), (0, 1), (1, 1), (2, 1)]);
        assert_eq!(all(Order::HorizontalReversed), vec![(2, 0), (1, 0), (0, 0), (2, 1), (1, 1), (0, 1)]);
        assert_eq!(all(Order::Vertical), vec![(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)]);
        assert_eq!(all(Order::VerticalReversed), vec![(2, 0), (2, 1), (1, 0), (1, 1), (0, 0), (0, 1)]);
    }

    #[test]
    fn nup_cells_stay_inside_and_apart() {
        let paper = a4();
        let area = paper.printable_in();
        for n in super::super::layout::NUP_CHOICES {
            let pages = vec![a4_page(); n as usize];
            let sides = plan(&Layout::NUp { per_sheet: n, order: Order::Horizontal, borders: false }, &pages, &paper, true);
            assert_eq!(sides.len(), 1);
            let Side::Cells(cells) = &sides[0] else { panic!() };
            assert_eq!(cells.len(), n as usize);
            for (i, c) in cells.iter().enumerate() {
                assert!(c.frame.x0 >= -1e-9 && c.frame.y0 >= -1e-9 && c.frame.x1 <= area.0 + 1e-9 && c.frame.y1 <= area.1 + 1e-9, "{n}-up cell {i}: {:?}", c.frame);
                for d in &cells[i + 1..] {
                    assert!(c.frame.intersect(d.frame).area() < 1e-9, "{n}-up: pages overlap");
                }
                // The turned page's box has the page's shape.
                let (w, h) = c.source.turned_pt(c.quarter);
                assert!((c.frame.width() / c.frame.height() - w / h).abs() < 1e-6);
            }
        }
        // 2-up on portrait paper: the paper is used in landscape, so the
        // pages are turned and the first one is at the top (the left of the
        // turned sheet).
        let sides = plan(&Layout::NUp { per_sheet: 2, order: Order::Horizontal, borders: true }, &[a4_page(), a4_page(), a4_page()], &paper, true);
        assert_eq!(sides.len(), 2, "3 pages 2-up: 2 sheets");
        let Side::Cells(c) = &sides[0] else { panic!() };
        assert_eq!(c[0].quarter, 1);
        assert!(c[0].frame.center().y > c[1].frame.center().y, "turned a quarter counter-clockwise, the first page is at the bottom");
        assert!(c[0].border);
        let Side::Cells(c) = &sides[1] else { panic!() };
        assert_eq!((c.len(), c[0].index), (1, 2));
    }

    #[test]
    fn booklet_order() {
        // 8 pages: sheet 1 front 8|1, back 2|7; sheet 2 front 6|3, back 4|5.
        let s = booklet_sides(8);
        assert_eq!(s, vec![[Some(7), Some(0)], [Some(1), Some(6)], [Some(5), Some(2)], [Some(3), Some(4)]]);
        // 5 pages are padded to 8 with blanks at the end.
        let s = booklet_sides(5);
        assert_eq!(s, vec![[None, Some(0)], [Some(1), None], [None, Some(2)], [Some(3), Some(4)]]);
        assert_eq!(booklet_sides(1), vec![[None, Some(0)], [None, None]]);
        assert!(booklet_wanted(0, Sides::Front) && !booklet_wanted(1, Sides::Front) && booklet_wanted(3, Sides::Back));
        // Each side: two pages against the fold, on the paper in landscape.
        let paper = a4();
        let sides = plan(&Layout::Booklet { sides: Sides::Both }, &vec![a4_page(); 4], &paper, true);
        assert_eq!(sides.len(), 2);
        let Side::Cells(c) = &sides[0] else { panic!() };
        assert_eq!((c[0].index, c[1].index), (3, 0));
        assert!(c.iter().all(|c| c.quarter == 1));
        // Turned: left page (index 3) at the bottom, touching the fold
        // (the middle of the paper) with its edge.
        let mid = paper.printable_in().1 / 2.0;
        assert!((c[0].frame.y0 - (mid + GUTTER_IN / 2.0)).abs() < 1e-6, "{:?}", c[0].frame);
        assert!((c[1].frame.y1 - (mid - GUTTER_IN / 2.0)).abs() < 1e-6, "{:?}", c[1].frame);
        let fronts = plan(&Layout::Booklet { sides: Sides::Front }, &vec![a4_page(); 8], &paper, true);
        assert_eq!(fronts.len(), 2);
    }

    #[test]
    fn poster_tiles_cover_the_page() {
        assert_eq!(poster_tiles((8.0, 10.0), (8.0, 10.0), 0.5), (1, 1));
        assert_eq!(poster_tiles((15.0, 10.0), (8.0, 10.0), 1.0), (2, 1), "8 + 7 = 15");
        assert_eq!(poster_tiles((15.1, 10.0), (8.0, 10.0), 1.0), (3, 1));
        assert_eq!(poster_tiles((16.0, 30.0), (8.0, 10.0), 0.0), (2, 3));
        // An A4 page at 200 % over A4 sheets with 5 mm margins and 10 mm
        // overlap; neighbours share the overlap.
        let paper = a4();
        let cells = poster_sheets(0, &a4_page(), 2.0, 10.0, &paper, false);
        assert_eq!(cells.len(), 9, "3 x 3: the printable area is smaller than the sheet");
        let area = paper.printable_in();
        for c in &cells {
            assert_eq!(c.clip, Rect::new(0.0, 0.0, area.0, area.1));
            assert_eq!(c.quarter, 0);
        }
        let dx = cells[0].frame.x0 - cells[1].frame.x0;
        assert!((dx - (area.0 - 10.0 / 25.4)).abs() < 1e-9);
        // The poster is centred on the tiles together.
        let left = cells[0].frame.x0;
        let right = area.0 - cells[2].frame.x1;
        assert!((left - right).abs() < 1e-9, "{left} {right}");
        // A landscape page turns when that needs fewer sheets.
        let land = Source::page(Size::new(1191.0, 842.0), 1.0);
        let up = poster_sheets(0, &land, 1.0, 10.0, &paper, false).len();
        let turned = poster_sheets(0, &land, 1.0, 10.0, &paper, true);
        assert!(turned.len() < up && turned[0].quarter == 1, "{} vs {up}", turned.len());
    }

    #[test]
    fn copies_keep_duplex_sheets_together() {
        let s = |v: &[i32]| v.iter().map(|&i| (i >= 0).then_some(i as usize)).collect::<Vec<_>>();
        assert_eq!(copy_sequence(3, 1, true, true), s(&[0, 1, 2]));
        assert_eq!(copy_sequence(3, 2, true, false), s(&[0, 1, 2, 0, 1, 2]));
        // Duplex: the second copy starts on a new sheet.
        assert_eq!(copy_sequence(3, 2, true, true), s(&[0, 1, 2, -1, 0, 1, 2]));
        assert_eq!(copy_sequence(4, 2, true, true), s(&[0, 1, 2, 3, 0, 1, 2, 3]));
        // Uncollated: each side twice; with duplex each sheet twice.
        assert_eq!(copy_sequence(3, 2, false, false), s(&[0, 0, 1, 1, 2, 2]));
        assert_eq!(copy_sequence(3, 2, false, true), s(&[0, 1, 0, 1, 2, -1, 2, -1]));
        assert!(copy_sequence(0, 3, true, true).is_empty());
        assert_eq!(copy_sequence(2, 0, true, false), s(&[0, 1]));
        assert!(forces_collation(&Layout::Booklet { sides: Sides::Both }));
    }
}
