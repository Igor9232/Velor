use std::ops::Range;

use vello::kurbo::{Point, Rect, Size};

/// Layout of all pages in document space (points), continuous from top to
/// bottom.
///
/// Pages sit in rows: one page per row ([`DocLayout::vertical`]) or two side
/// by side ([`DocLayout::spreads`]). Rows are stacked top to bottom,
/// separated by `gap` and surrounded by `margin`. Immutable once built;
/// build a new one when the document or the layout changes.
#[derive(Debug, Clone, Default)]
pub struct DocLayout {
    pages: Vec<Rect>,
    /// Rows top to bottom: the pages in each and its vertical extent.
    rows: Vec<Row>,
    /// Row of each page.
    row_of: Vec<usize>,
    extent: Size,
    /// Paged mode ([`DocLayout::with_paging`]): the row shown, and the
    /// continuous layout it was made from.
    paged: Option<(usize, Box<DocLayout>)>,
    /// Laid out right to left ([`DocLayout::right_to_left`]).
    rtl: bool,
}

#[derive(Debug, Clone)]
struct Row {
    pages: Range<usize>,
    y0: f64,
    y1: f64,
}

impl DocLayout {
    /// Default gap between pages and margin around the document, in points.
    pub const DEFAULT_GAP: f64 = 12.0;
    pub const DEFAULT_MARGIN: f64 = 12.0;

    /// One page per row, each horizontally centred on the widest page.
    pub fn vertical(sizes: impl IntoIterator<Item = Size>, gap: f64, margin: f64) -> Self {
        let sizes: Vec<Size> = sizes.into_iter().collect();
        let max_w = sizes.iter().fold(0.0_f64, |m, s| m.max(s.width));
        let mut y = margin;
        let mut pages = Vec::with_capacity(sizes.len());
        let mut rows = Vec::with_capacity(sizes.len());
        for (i, s) in sizes.iter().enumerate() {
            let x = margin + (max_w - s.width) * 0.5;
            pages.push(Rect::new(x, y, x + s.width, y + s.height));
            rows.push(Row { pages: i..i + 1, y0: y, y1: y + s.height });
            y += s.height + gap;
        }
        let height = if sizes.is_empty() { 2.0 * margin } else { y - gap + margin };
        let row_of = (0..sizes.len()).collect();
        Self { pages, rows, row_of, extent: Size::new(max_w + 2.0 * margin, height), paged: None, rtl: false }
    }

    /// Two pages side by side, as in a book: pages 1 and 2, 3 and 4, ... (or,
    /// with `cover`, the first page alone on the right and then 2 and 3, 4
    /// and 5, ...). The pages of a row meet at the middle of the document
    /// (`gap` apart) and are centred on each other vertically; a page alone
    /// in its row stays in its column.
    pub fn spreads(sizes: impl IntoIterator<Item = Size>, gap: f64, margin: f64, cover: bool) -> Self {
        let sizes: Vec<Size> = sizes.into_iter().collect();
        let n = sizes.len();
        let max_w = sizes.iter().fold(0.0_f64, |m, s| m.max(s.width));
        // The line between the two columns.
        let mid = margin + max_w + gap * 0.5;
        let mut pages = vec![Rect::ZERO; n];
        let mut rows = Vec::with_capacity(n / 2 + 1);
        let mut row_of = vec![0; n];
        let mut y = margin;
        let mut i = 0;
        while i < n {
            // (left, right) page of this row.
            let (left, right) = if cover && i == 0 {
                (None, Some(0))
            } else if i + 1 < n {
                (Some(i), Some(i + 1))
            } else {
                (Some(i), None)
            };
            let h = [left, right].iter().flatten().fold(0.0_f64, |m, &p| m.max(sizes[p].height));
            if let Some(p) = left {
                let s = sizes[p];
                let top = y + (h - s.height) * 0.5;
                pages[p] = Rect::new(mid - gap * 0.5 - s.width, top, mid - gap * 0.5, top + s.height);
            }
            if let Some(p) = right {
                let s = sizes[p];
                let top = y + (h - s.height) * 0.5;
                pages[p] = Rect::new(mid + gap * 0.5, top, mid + gap * 0.5 + s.width, top + s.height);
            }
            let first = left.or(right).unwrap_or(i);
            let end = right.or(left).unwrap_or(i) + 1;
            row_of[first..end].fill(rows.len());
            rows.push(Row { pages: first..end, y0: y, y1: y + h });
            y += h + gap;
            i = end;
        }
        let height = if n == 0 { 2.0 * margin } else { y - gap + margin };
        Self { pages, rows, row_of, extent: Size::new(2.0 * max_w + gap + 2.0 * margin, height), paged: None, rtl: false }
    }

    /// [`DocLayout::spreads`] for documents read right to left
    /// (`/ViewerPreferences /Direction /R2L`): the first page of a row is on
    /// the right, the cover (with `cover`) alone on the left, an odd last
    /// page in the right column.
    pub fn spreads_rtl(sizes: impl IntoIterator<Item = Size>, gap: f64, margin: f64, cover: bool) -> Self {
        Self::spreads(sizes, gap, margin, cover).right_to_left()
    }

    /// This layout mirrored left to right (rows read right to left). Rows
    /// and their order stay (a vertical layout, centred, looks the same).
    /// Applied once (a layout that is right to left already is returned as
    /// it is).
    pub fn right_to_left(mut self) -> Self {
        if self.rtl {
            return self;
        }
        if let Some((row, base)) = self.paged.take() {
            let page = base.rows[row].pages.start;
            return base.right_to_left().with_paging(Some(page));
        }
        let w = self.extent.width;
        for r in &mut self.pages {
            *r = Rect::new(w - r.x1, r.y0, w - r.x0, r.y1);
        }
        self.rtl = true;
        self
    }

    /// Whether the layout is right to left ([`DocLayout::right_to_left`]).
    pub fn is_right_to_left(&self) -> bool {
        self.rtl
    }

    /// Paged mode ("page by page"): only the row of `current_page` is laid
    /// out as visible. Every row is moved to the top of the document (each
    /// on its own, at the margin), the extent is that of the current row
    /// with the margins, and [`DocLayout::pages_in`], [`DocLayout::page_at`]
    /// and [`DocLayout::doc_to_page`] only ever give pages of the current
    /// row, so neighbouring rows are neither drawn nor hit. `None` gives the
    /// continuous layout back. Cheap to call again with another page.
    pub fn with_paging(mut self, current_page: Option<usize>) -> Self {
        let base = match self.paged.take() {
            Some((_, b)) => *b,
            None => self,
        };
        let Some(page) = current_page.filter(|_| !base.pages.is_empty()) else { return base };
        let page = page.min(base.pages.len() - 1);
        let row = base.row_of[page];
        let margin = base.rows.first().map_or(0.0, |r| r.y0);
        let mut out = base.clone();
        for (k, r) in out.rows.iter_mut().enumerate() {
            let dy = margin - base.rows[k].y0;
            for p in r.pages.clone() {
                out.pages[p] = out.pages[p] + vello::kurbo::Vec2::new(0.0, dy);
            }
            r.y0 += dy;
            r.y1 += dy;
        }
        let h = base.rows[row].y1 - base.rows[row].y0;
        out.extent = Size::new(base.extent.width, h + 2.0 * margin);
        out.paged = Some((row, Box::new(base)));
        out
    }

    /// In paged mode: the row shown ([`DocLayout::with_paging`]).
    pub fn paged_row(&self) -> Option<usize> {
        self.paged.as_ref().map(|p| p.0)
    }

    /// The number of rows (pages, or pairs of pages in spreads).
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The row of page `index`.
    pub fn row_of(&self, index: usize) -> usize {
        self.row_of[index]
    }

    /// The first page of row `row`.
    pub fn row_first_page(&self, row: usize) -> usize {
        self.rows[row].pages.start
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Rectangle of page `index` in document space.
    pub fn page_rect(&self, index: usize) -> Rect {
        self.pages[index]
    }

    pub fn page_rects(&self) -> &[Rect] {
        &self.pages
    }

    /// Total size of the laid out document, including margins.
    pub fn extent(&self) -> Size {
        self.extent
    }

    /// The pages in the same row as page `index` (itself alone in a
    /// vertical layout).
    pub fn row_pages(&self, index: usize) -> Range<usize> {
        self.rows[self.row_of[index]].pages.clone()
    }

    /// The rectangle around the pages in the row of page `index`.
    pub fn row_rect(&self, index: usize) -> Rect {
        let row = &self.rows[self.row_of[index]];
        row.pages.clone().map(|p| self.pages[p]).fold(self.pages[row.pages.start], |a, b| a.union(b))
    }

    /// Indices of all pages whose row intersects `rect` vertically
    /// (document space). O(log n).
    pub fn pages_in(&self, rect: Rect) -> Range<usize> {
        if let Some((row, _)) = &self.paged {
            let r = &self.rows[*row];
            return if r.y1 > rect.y0 && r.y0 < rect.y1 { r.pages.clone() } else { r.pages.start..r.pages.start };
        }
        let start = self.rows.partition_point(|r| r.y1 <= rect.y0);
        let end = self.rows.partition_point(|r| r.y0 < rect.y1);
        if end <= start {
            let p = self.rows.get(start).map_or(self.pages.len(), |r| r.pages.start);
            return p..p;
        }
        self.rows[start].pages.start..self.rows[end - 1].pages.end
    }

    /// Index of the page containing document-space `y`, or the nearest page
    /// if `y` falls into a gap or outside the document (in a row of two, the
    /// first). `None` when empty.
    pub fn page_at(&self, y: f64) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        if let Some((row, _)) = &self.paged {
            return Some(self.rows[*row].pages.start);
        }
        let i = self.rows.partition_point(|r| r.y1 <= y).min(self.rows.len() - 1);
        Some(self.rows[i].pages.start)
    }

    /// Convert a document-space point to (page index, page-space point): the
    /// page of the row at `p.y` that contains `p.x`, or the nearer one.
    pub fn doc_to_page(&self, p: Point) -> Option<(usize, Point)> {
        let first = self.page_at(p.y)?;
        let i = self.row_pages(first)
            .min_by(|&a, &b| {
                let d = |i: usize| {
                    let r = self.pages[i];
                    (r.x0 - p.x).max(p.x - r.x1).max(0.0)
                };
                d(a).total_cmp(&d(b))
            })
            .unwrap_or(first);
        let r = self.pages[i];
        Some((i, Point::new(p.x - r.x0, p.y - r.y0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_layout() {
        let l = DocLayout::vertical(
            [Size::new(100.0, 200.0), Size::new(50.0, 100.0), Size::new(100.0, 200.0)],
            10.0,
            5.0,
        );
        assert_eq!(l.page_rect(0), Rect::new(5.0, 5.0, 105.0, 205.0));
        assert_eq!(l.page_rect(1), Rect::new(30.0, 215.0, 80.0, 315.0));
        assert_eq!(l.extent(), Size::new(110.0, 530.0));
        assert_eq!(l.pages_in(Rect::new(0.0, 0.0, 10.0, 210.0)), 0..1);
        assert_eq!(l.pages_in(Rect::new(0.0, 204.0, 10.0, 216.0)), 0..2);
        assert_eq!(l.pages_in(Rect::new(0.0, 206.0, 10.0, 214.0)), 1..1);
        assert_eq!(l.page_at(0.0), Some(0));
        assert_eq!(l.page_at(250.0), Some(1));
        assert_eq!(l.page_at(9999.0), Some(2));
        assert_eq!(l.row_pages(1), 1..2);
        assert_eq!(l.row_rect(1), l.page_rect(1));
        assert_eq!(l.doc_to_page(Point::new(40.0, 230.0)), Some((1, Point::new(10.0, 15.0))));
    }

    #[test]
    fn spreads_pair_pages_side_by_side() {
        // Five pages; page 2 is shorter and narrower.
        let sizes = [Size::new(100.0, 200.0), Size::new(100.0, 200.0), Size::new(60.0, 100.0), Size::new(100.0, 200.0), Size::new(100.0, 200.0)];
        let l = DocLayout::spreads(sizes, 10.0, 5.0, false);
        // Middle line at 5 + 100 + 5 = 110.
        assert_eq!(l.page_rect(0), Rect::new(5.0, 5.0, 105.0, 205.0));
        assert_eq!(l.page_rect(1), Rect::new(115.0, 5.0, 215.0, 205.0));
        // Row 2: page 2 (left, centred vertically on page 3) and page 3.
        assert_eq!(l.page_rect(2), Rect::new(45.0, 265.0, 105.0, 365.0));
        assert_eq!(l.page_rect(3), Rect::new(115.0, 215.0, 215.0, 415.0));
        // The odd last page alone, in the left column.
        assert_eq!(l.page_rect(4), Rect::new(5.0, 425.0, 105.0, 625.0));
        assert_eq!(l.extent(), Size::new(220.0, 630.0));
        assert_eq!(l.row_pages(3), 2..4);
        assert_eq!(l.row_rect(2), Rect::new(45.0, 215.0, 215.0, 415.0));
        // Rows, not pages, decide what is visible and where y is.
        assert_eq!(l.pages_in(Rect::new(0.0, 210.0, 10.0, 220.0)), 2..4);
        assert_eq!(l.pages_in(Rect::new(0.0, 0.0, 10.0, 216.0)), 0..4);
        assert_eq!(l.pages_in(Rect::new(0.0, 206.0, 10.0, 214.0)), 2..2);
        assert_eq!(l.page_at(300.0), Some(2));
        assert_eq!(l.page_at(9999.0), Some(4));
        // The page under a point is chosen by x as well.
        assert_eq!(l.doc_to_page(Point::new(150.0, 300.0)), Some((3, Point::new(35.0, 85.0))));
        assert_eq!(l.doc_to_page(Point::new(50.0, 300.0)), Some((2, Point::new(5.0, 35.0))));
        assert_eq!(l.doc_to_page(Point::new(0.0, 100.0)).map(|p| p.0), Some(0), "left of everything");
        assert_eq!(l.doc_to_page(Point::new(999.0, 100.0)).map(|p| p.0), Some(1), "right of everything");
    }

    #[test]
    fn spreads_with_a_cover_start_on_the_right() {
        let sizes = [Size::new(100.0, 200.0); 4];
        let l = DocLayout::spreads(sizes, 10.0, 5.0, true);
        assert_eq!(l.page_rect(0), Rect::new(115.0, 5.0, 215.0, 205.0));
        assert_eq!(l.row_pages(0), 0..1);
        assert_eq!(l.row_pages(1), 1..3);
        assert_eq!(l.row_pages(2), 1..3);
        assert_eq!(l.page_rect(1).x0, 5.0);
        assert_eq!(l.page_rect(2).x0, 115.0);
        // Page 3 alone at the end, on the left.
        assert_eq!(l.row_pages(3), 3..4);
        assert_eq!(l.page_rect(3), Rect::new(5.0, 425.0, 105.0, 625.0));
        assert_eq!(l.page_at(100.0), Some(0));
        assert_eq!(l.page_at(300.0), Some(1));
        // Empty documents.
        let e = DocLayout::spreads(std::iter::empty(), 10.0, 5.0, true);
        assert_eq!(e.page_count(), 0);
        assert_eq!(e.page_at(0.0), None);
        assert_eq!(e.pages_in(Rect::new(0.0, 0.0, 10.0, 10.0)), 0..0);
    }

    #[test]
    fn right_to_left_spreads_start_on_the_right() {
        let sizes = [Size::new(100.0, 200.0); 5];
        let l = DocLayout::spreads_rtl(sizes, 10.0, 5.0, false);
        assert!(l.is_right_to_left());
        // Extent 220 wide: the first page of each row on the right.
        assert_eq!(l.page_rect(0), Rect::new(115.0, 5.0, 215.0, 205.0));
        assert_eq!(l.page_rect(1), Rect::new(5.0, 5.0, 105.0, 205.0));
        assert_eq!(l.page_rect(2).x0, 115.0);
        assert_eq!(l.page_rect(3).x0, 5.0);
        // The odd last page in the right column.
        assert_eq!(l.page_rect(4), Rect::new(115.0, 425.0, 215.0, 625.0));
        assert_eq!(l.row_pages(1), 0..2);
        // Hit testing follows the mirrored places.
        assert_eq!(l.doc_to_page(Point::new(150.0, 100.0)), Some((0, Point::new(35.0, 95.0))));
        assert_eq!(l.doc_to_page(Point::new(50.0, 100.0)).map(|p| p.0), Some(1));
        // A cover alone on the left.
        let c = DocLayout::spreads_rtl([Size::new(100.0, 200.0); 3], 10.0, 5.0, true);
        assert_eq!(c.page_rect(0).x0, 5.0);
        assert_eq!(c.page_rect(1).x0, 115.0);
        assert_eq!(c.page_rect(2).x0, 5.0);
        // Once only; a vertical layout looks the same.
        assert_eq!(c.clone().right_to_left().page_rects(), c.page_rects());
        let v = DocLayout::vertical([Size::new(100.0, 200.0), Size::new(50.0, 100.0)], 10.0, 5.0);
        assert_eq!(v.clone().right_to_left().page_rects(), v.page_rects());
        // The default is left to right.
        assert!(!DocLayout::spreads(sizes, 10.0, 5.0, false).is_right_to_left());
    }

    #[test]
    fn paged_mode_shows_one_row() {
        let sizes = [Size::new(100.0, 200.0), Size::new(50.0, 100.0), Size::new(100.0, 300.0)];
        let cont = DocLayout::vertical(sizes, 10.0, 5.0);
        let l = cont.clone().with_paging(Some(1));
        assert_eq!(l.paged_row(), Some(1));
        // The current row at the top, the extent its own.
        assert_eq!(l.page_rect(1), Rect::new(30.0, 5.0, 80.0, 105.0));
        assert_eq!(l.extent(), Size::new(110.0, 110.0));
        // Only it is visible and hit, wherever the view is.
        assert_eq!(l.pages_in(Rect::new(0.0, 0.0, 110.0, 10_000.0)), 1..2);
        assert_eq!(l.pages_in(Rect::new(0.0, 200.0, 110.0, 300.0)), 1..1);
        assert_eq!(l.page_at(0.0), Some(1));
        assert_eq!(l.page_at(9999.0), Some(1));
        assert_eq!(l.doc_to_page(Point::new(40.0, 20.0)), Some((1, Point::new(10.0, 15.0))));
        // Another page; continuous again.
        let l = l.with_paging(Some(2));
        assert_eq!(l.page_rect(2), Rect::new(5.0, 5.0, 105.0, 305.0));
        assert_eq!(l.extent().height, 310.0);
        assert_eq!(l.pages_in(Rect::new(0.0, 0.0, 10.0, 10.0)), 2..3);
        let back = l.with_paging(None);
        assert_eq!(back.paged_row(), None);
        assert_eq!(back.page_rects(), cont.page_rects());
        assert_eq!(back.extent(), cont.extent());
        // Spreads: the pair is the row; right to left keeps paging.
        let s = DocLayout::spreads([Size::new(100.0, 200.0); 4], 10.0, 5.0, false).with_paging(Some(3));
        assert_eq!(s.paged_row(), Some(1));
        assert_eq!(s.pages_in(Rect::new(0.0, 0.0, 10.0, 10.0)), 2..4);
        assert_eq!(s.page_rect(2), Rect::new(5.0, 5.0, 105.0, 205.0));
        let r = s.right_to_left();
        assert_eq!((r.paged_row(), r.is_right_to_left()), (Some(1), true));
        assert_eq!(r.page_rect(2), Rect::new(115.0, 5.0, 215.0, 205.0));
        assert_eq!((r.row_count(), r.row_of(3), r.row_first_page(1)), (2, 1, 2));
        // Out of range clamps; empty stays empty.
        assert_eq!(cont.clone().with_paging(Some(99)).paged_row(), Some(2));
        assert_eq!(DocLayout::vertical(std::iter::empty(), 10.0, 5.0).with_paging(Some(0)).paged_row(), None);
    }
}
