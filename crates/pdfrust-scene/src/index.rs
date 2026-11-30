//! Spatial index over long sequences of sibling nodes.
//!
//! A display list is walked in drawing order, and a subtree whose bounding
//! box misses the region is skipped as a whole. That is not enough for pages
//! that are one long sequence of very many small items (maps, CAD drawings,
//! dense posters): every tile, and every piece a dense tile is split into,
//! would test each of the hundreds of thousands of items.
//!
//! The children of every bracket (and the top level of the list) form a
//! sequence of sibling *nodes*: a node is either a leaf entry or a whole
//! `PushClip`/`PushGroup` ... `Pop` subtree, with the subtree's bounding box.
//! For each sequence of at least [`MIN_RUN`] nodes, a uniform grid over the
//! sequence's bounding box lists the nodes overlapping each cell, so a walk
//! only visits the nodes near the region, still in drawing order. Indexing
//! subtrees and not only consecutive leaves matters for PDFs from
//! Illustrator, InDesign, Skia or Chrome, which wrap every few items in
//! `q ... W n ... Q`.

use pdfrust_core::kurbo::Rect;

use crate::list::{Entry, Item, is_empty, overlaps, union, EMPTY};

/// Shortest sequence (in nodes) worth indexing.
pub(crate) const MIN_RUN: usize = 512;
/// Target number of nodes per cell (before counting overlaps).
const ITEMS_PER_CELL: usize = 8;
/// Maximum grid resolution per axis (cell coordinates fit in a `u16`).
const MAX_CELLS_PER_AXIS: usize = 512;
/// Nodes overlapping more cells than this go to the `large` list instead.
const MAX_CELLS_PER_ITEM: usize = 64;
/// Sequences nested deeper than this are not indexed (walked linearly).
/// Walking an indexed subtree recurses, so this bounds the recursion.
const MAX_INDEX_DEPTH: u32 = 32;

/// One past the last entry of the node starting at entry `i`: the matching
/// `Pop` + 1 for a bracket, `i + 1` for a leaf.
#[inline]
pub(crate) fn node_end(entries: &[Entry], i: usize) -> usize {
    match entries[i].item {
        Item::PushClip { end, .. } | Item::PushGroup { end, .. } if end > i && end < entries.len() => end + 1,
        _ => i + 1,
    }
}

/// Whether entry `i` starts a subtree.
#[inline]
pub(crate) fn is_bracket(e: &Entry) -> bool {
    matches!(e.item, Item::PushClip { .. } | Item::PushGroup { .. })
}

/// See [`LeafRun::plan`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Plan {
    Skip,
    All,
    Index,
}

/// Iterator over the nodes of a sequence (see [`LeafRun::nodes`]).
pub(crate) struct Nodes<'e> {
    entries: &'e [Entry],
    i: usize,
    end: usize,
    leaves_only: bool,
}

impl Iterator for Nodes<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.i >= self.end {
            return None;
        }
        let i = self.i;
        self.i = if self.leaves_only { i + 1 } else { node_end(self.entries, i) };
        Some(i)
    }
}

pub(crate) struct LeafRun {
    /// Index of the first entry of the sequence (its first node).
    pub(crate) start: u32,
    /// One past the last entry of the sequence's last node.
    pub(crate) end: u32,
    bbox: Rect,
    cols: u32,
    rows: u32,
    /// Cells per list-space unit.
    fx: f64,
    fy: f64,
    /// CSR layout: the nodes of cell `c` are `items[offsets[c]..offsets[c + 1]]`,
    /// ascending entry indices of their first entry.
    offsets: Vec<u32>,
    items: Vec<u32>,
    /// Nodes spanning many cells, ascending; candidates for every query.
    large: Vec<u32>,
    /// Every node is a single leaf entry (no subtrees in the sequence).
    leaves_only: bool,
}

impl LeafRun {
    /// Index the sequence of nodes starting at `nodes` (entry indices,
    /// ascending), which ends just before entry `end`.
    fn build(entries: &[Entry], nodes: &[u32], end: usize) -> Self {
        let bbox = nodes.iter().fold(EMPTY, |b, &i| union(b, entries[i as usize].bbox));
        let n = nodes.len();
        let (w, h) = (bbox.width().max(1e-9), bbox.height().max(1e-9));
        let cells = (n / ITEMS_PER_CELL).max(1) as f64;
        let cols = ((cells * w / h).sqrt().ceil() as usize).clamp(1, MAX_CELLS_PER_AXIS);
        let rows = ((cells / cols as f64).ceil() as usize).clamp(1, MAX_CELLS_PER_AXIS);
        let mut this = Self {
            start: nodes[0],
            end: end as u32,
            bbox,
            cols: cols as u32,
            rows: rows as u32,
            fx: cols as f64 / w,
            fy: rows as f64 / h,
            offsets: vec![0; cols * rows + 1],
            items: Vec::new(),
            large: Vec::new(),
            leaves_only: n == end - nodes[0] as usize,
        };
        // Pass 1: count per cell. `u16::MAX` in the first slot: not in a cell.
        const NONE: [u16; 4] = [u16::MAX; 4];
        let mut spans: Vec<[u16; 4]> = Vec::with_capacity(n);
        for &i in nodes {
            let b = &entries[i as usize].bbox;
            if is_empty(b) || !(b.x0.is_finite() && b.y0.is_finite() && b.x1.is_finite() && b.y1.is_finite()) {
                // Overlaps nothing (and cannot be placed in a cell).
                spans.push(NONE);
                continue;
            }
            let (c0, r0, c1, r1) = this.cell_range(b);
            if (c1 - c0 + 1) * (r1 - r0 + 1) > MAX_CELLS_PER_ITEM {
                this.large.push(i);
                spans.push(NONE);
                continue;
            }
            for r in r0..=r1 {
                for c in c0..=c1 {
                    this.offsets[r * cols + c + 1] += 1;
                }
            }
            spans.push([c0 as u16, r0 as u16, c1 as u16, r1 as u16]);
        }
        for i in 1..this.offsets.len() {
            this.offsets[i] += this.offsets[i - 1];
        }
        // Pass 2: fill, in node order, so every cell's list is ascending.
        let mut cursor = this.offsets.clone();
        this.items = vec![0; *this.offsets.last().unwrap() as usize];
        for (&i, span) in nodes.iter().zip(&spans) {
            if span[0] == u16::MAX {
                continue;
            }
            let [c0, r0, c1, r1] = span.map(|v| v as usize);
            for r in r0..=r1 {
                for c in c0..=c1 {
                    let slot = &mut cursor[r * cols + c];
                    this.items[*slot as usize] = i;
                    *slot += 1;
                }
            }
        }
        this
    }

    #[inline]
    fn cell_x(&self, v: f64) -> usize {
        (((v - self.bbox.x0) * self.fx).floor().max(0.0) as usize).min(self.cols as usize - 1)
    }

    #[inline]
    fn cell_y(&self, v: f64) -> usize {
        (((v - self.bbox.y0) * self.fy).floor().max(0.0) as usize).min(self.rows as usize - 1)
    }

    /// Inclusive cell range covered by `r` (clamped to the grid).
    #[inline]
    fn cell_range(&self, r: &Rect) -> (usize, usize, usize, usize) {
        (self.cell_x(r.x0), self.cell_y(r.y0), self.cell_x(r.x1), self.cell_y(r.y1))
    }

    pub(crate) fn bytes(&self) -> usize {
        (self.offsets.capacity() + self.items.capacity() + self.large.capacity()) * 4
    }

    #[inline]
    fn cell(&self, r: usize, c: usize) -> &[u32] {
        let k = r * self.cols as usize + c;
        &self.items[self.offsets[k] as usize..self.offsets[k + 1] as usize]
    }

    /// Whether a query over `covered` cells is better served by visiting
    /// every node: gathering candidates would cost more than testing them.
    #[inline]
    fn scan_all(&self, covered: usize) -> bool {
        covered * 3 >= self.cols as usize * self.rows as usize
    }

    /// How a walk should visit the sequence for `region`: not at all,
    /// every node ([`LeafRun::nodes`]), or through [`LeafRun::candidates`].
    #[inline]
    pub(crate) fn plan(&self, region: &Rect) -> Plan {
        if !overlaps(&self.bbox, region) {
            return Plan::Skip;
        }
        let (c0, r0, c1, r1) = self.cell_range(region);
        if self.scan_all((c1 - c0 + 1) * (r1 - r0 + 1)) { Plan::All } else { Plan::Index }
    }

    /// The first entry of every node of the sequence, in order.
    pub(crate) fn nodes<'e>(&self, entries: &'e [Entry]) -> Nodes<'e> {
        Nodes { entries, i: self.start as usize, end: self.end as usize, leaves_only: self.leaves_only }
    }

    /// Call `f` with every node of the sequence.
    fn for_each_node(&self, entries: &[Entry], f: impl FnMut(usize)) {
        self.nodes(entries).for_each(f);
    }

    /// Append the first entry index of every node of the sequence that may
    /// overlap `region` to `out`, ascending (drawing order), each once. A
    /// superset: callers still test each node's bounding box. `bits` is
    /// scratch space that is all zeros before and after the call.
    pub(crate) fn candidates(&self, entries: &[Entry], region: &Rect, bits: &mut Vec<u64>, out: &mut Vec<u32>) {
        if !overlaps(&self.bbox, region) {
            return;
        }
        let (c0, r0, c1, r1) = self.cell_range(region);
        let covered = (c1 - c0 + 1) * (r1 - r0 + 1);
        if self.scan_all(covered) {
            self.for_each_node(entries, |i| out.push(i as u32));
            return;
        }
        if covered == 1 && self.large.is_empty() {
            out.extend_from_slice(self.cell(r0, c0));
            return;
        }
        // Mark candidates in a bitset over the sequence's entries, then read
        // them back in ascending order (no sort, no duplicates).
        let start = self.start as usize;
        let words = (self.end as usize - start).div_ceil(64);
        if bits.len() < words {
            bits.resize(words, 0);
        }
        let (mut lo, mut hi) = (usize::MAX, 0usize);
        let mut mark = |i: u32| {
            let k = i as usize - start;
            let w = k >> 6;
            bits[w] |= 1 << (k & 63);
            lo = lo.min(w);
            hi = hi.max(w);
        };
        for &i in &self.large {
            mark(i);
        }
        for r in r0..=r1 {
            for c in c0..=c1 {
                for &i in self.cell(r, c) {
                    mark(i);
                }
            }
        }
        if lo > hi {
            return;
        }
        for (w, word) in bits[lo..=hi].iter_mut().enumerate() {
            let mut v = std::mem::take(word);
            let base = start + (lo + w) * 64;
            while v != 0 {
                out.push((base + v.trailing_zeros() as usize) as u32);
                v &= v - 1;
            }
        }
    }
}

/// Index every sequence of at least [`MIN_RUN`] sibling nodes of `entries`
/// (the top level and the children of each bracket, nested up to
/// [`MAX_INDEX_DEPTH`]). The result is sorted by `start`; starts are unique.
pub(crate) fn build_runs(entries: &[Entry]) -> Vec<LeafRun> {
    // A list with a bracket whose `end` is not a later entry cannot be
    // split into nodes reliably: leave it unindexed (walked linearly).
    let malformed = entries.iter().enumerate().any(|(i, e)| match e.item {
        Item::PushClip { end, .. } | Item::PushGroup { end, .. } => {
            !(end > i && end < entries.len() && matches!(entries[end].item, Item::Pop))
        }
        _ => false,
    });
    if malformed {
        return Vec::new();
    }
    let mut runs = Vec::new();
    let mut nodes: Vec<u32> = Vec::new();
    let mut flush = |nodes: &mut Vec<u32>, end: usize| {
        if nodes.len() >= MIN_RUN {
            runs.push(LeafRun::build(entries, nodes, end));
        }
        nodes.clear();
    };
    // Sequences still to split into nodes: (first entry, end, depth).
    let mut seqs: Vec<(usize, usize, u32)> = vec![(0, entries.len(), 0)];
    while let Some((lo, hi, depth)) = seqs.pop() {
        let mut i = lo;
        while i < hi {
            if matches!(entries[i].item, Item::Pop) {
                // Unmatched: it ends a sequence (as the walkers treat it).
                flush(&mut nodes, i);
                i += 1;
                continue;
            }
            let next = node_end(entries, i);
            if next > i + 2 && depth < MAX_INDEX_DEPTH {
                seqs.push((i + 1, next - 1, depth + 1));
            }
            nodes.push(i as u32);
            i = next;
        }
        flush(&mut nodes, hi);
    }
    runs.sort_by_key(|r| r.start);
    runs
}

/// Cursor over the runs of a list for a forward walk: `take(i)` returns the
/// run starting at entry `i`, if any. `i` must not decrease between calls.
pub(crate) struct RunCursor<'a> {
    runs: &'a [LeafRun],
    next: usize,
}

impl<'a> RunCursor<'a> {
    #[cfg(test)]
    pub(crate) fn new(runs: &'a [LeafRun]) -> Self {
        Self { runs, next: 0 }
    }

    /// A cursor for a walk that starts at entry `i`.
    pub(crate) fn at(runs: &'a [LeafRun], i: usize) -> Self {
        Self { runs, next: runs.partition_point(|r| (r.start as usize) < i) }
    }

    #[inline]
    pub(crate) fn take(&mut self, i: usize) -> Option<&'a LeafRun> {
        while let Some(run) = self.runs.get(self.next) {
            let start = run.start as usize;
            if start > i {
                return None;
            }
            self.next += 1;
            if start == i {
                return Some(run);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::{Brush, Shape};
    use pdfrust_core::kurbo::Affine;
    use pdfrust_core::peniko::{Color, Fill};

    fn leaf(bbox: Rect) -> Entry {
        Entry {
            bbox,
            item: Item::Fill {
                shape: Shape::Rect(bbox),
                transform: Affine::IDENTITY,
                rule: Fill::NonZero,
                brush: Brush::Solid(Color::BLACK),
            },
        }
    }

    /// Deterministic pseudo-random rectangles on a 1000 x 600 page.
    fn scattered(n: usize) -> Vec<Entry> {
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f64 / (1u64 << 53) as f64
        };
        (0..n)
            .map(|k| {
                let (x, y) = (next() * 1000.0, next() * 600.0);
                // A few large items among many small ones.
                let size = if k % 97 == 0 { 400.0 } else { 1.0 + next() * 12.0 };
                leaf(Rect::new(x, y, x + size, y + size * 0.6))
            })
            .collect()
    }

    /// Each leaf of `scattered(n)` wrapped in a clip of its own bbox, the
    /// whole thing wrapped in one more clip (`q W n ... Q` everywhere).
    fn wrapped(n: usize) -> Vec<Entry> {
        let mut out = vec![Entry {
            bbox: Rect::new(0.0, 0.0, 2000.0, 2000.0),
            item: Item::PushClip { shape: Shape::Rect(Rect::new(0.0, 0.0, 2000.0, 2000.0)), rule: Fill::NonZero, end: 0 },
        }];
        let mut all = EMPTY;
        for e in scattered(n) {
            let b = e.bbox;
            all = union(all, b);
            let at = out.len();
            out.push(Entry { bbox: b, item: Item::PushClip { shape: Shape::Rect(b), rule: Fill::NonZero, end: at + 2 } });
            out.push(e);
            out.push(Entry { bbox: b, item: Item::Pop });
        }
        let end = out.len();
        out[0].bbox = all;
        if let Item::PushClip { end: x, .. } = &mut out[0].item {
            *x = end;
        }
        out.push(Entry { bbox: all, item: Item::Pop });
        out
    }

    fn regions() -> [Rect; 6] {
        [
            Rect::new(10.0, 10.0, 30.0, 25.0),
            Rect::new(500.0, 300.0, 500.5, 300.5),
            Rect::new(-50.0, -50.0, 5.0, 5.0),
            Rect::new(0.0, 0.0, 1000.0, 600.0),
            Rect::new(900.0, 0.0, 2000.0, 100.0),
            Rect::new(2000.0, 2000.0, 2100.0, 2100.0),
        ]
    }

    /// Both queries of `run` against a linear scan of its nodes.
    fn check_run(entries: &[Entry], run: &LeafRun) {
        let mut bits = Vec::new();
        for region in regions() {
            let mut want = Vec::new();
            run.for_each_node(entries, |i| {
                if overlaps(&entries[i].bbox, &region) {
                    want.push(i);
                }
            });
            // Ordered: ascending, no duplicates, a superset of `want`.
            let mut cands = Vec::new();
            run.candidates(entries, &region, &mut bits, &mut cands);
            assert!(cands.windows(2).all(|w| w[0] < w[1]), "not ascending for {region:?}");
            assert!(bits.iter().all(|&w| w == 0), "scratch not cleared");
            let got: Vec<usize> =
                cands.iter().map(|&i| i as usize).filter(|&i| overlaps(&entries[i].bbox, &region)).collect();
            assert_eq!(got, want, "{region:?}");
            // A small region must not visit the whole run.
            if region.width() < 50.0 && !want.is_empty() {
                assert!(cands.len() < 500, "{} candidates for {region:?}", cands.len());
            }
        }
    }

    #[test]
    fn query_matches_linear_scan() {
        let entries = scattered(5000);
        let runs = build_runs(&entries);
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert_eq!((run.start, run.end), (0, 5000));
        check_run(&entries, run);
    }

    #[test]
    fn sibling_subtrees_are_indexed() {
        // 5000 clipped leaves inside one more clip: one sequence of 5000
        // subtree nodes, at depth 1; their single-leaf children are too
        // short to index.
        let entries = wrapped(5000);
        let runs = build_runs(&entries);
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert_eq!((run.start as usize, run.end as usize), (1, entries.len() - 1));
        check_run(&entries, run);
    }

    #[test]
    fn runs_are_found_at_every_depth_and_by_cursor() {
        let mut entries = scattered(MIN_RUN - 1); // too short, but ...
        entries.push(Entry {
            bbox: Rect::new(0.0, 0.0, 1000.0, 600.0),
            item: Item::PushClip { shape: Shape::Rect(Rect::new(0.0, 0.0, 1000.0, 600.0)), rule: Fill::NonZero, end: 0 },
        });
        let inner_start = entries.len();
        entries.extend(scattered(MIN_RUN + 10));
        let inner_end = entries.len();
        entries.push(Entry { bbox: Rect::new(0.0, 0.0, 1000.0, 600.0), item: Item::Pop });
        if let Item::PushClip { end, .. } = &mut entries[inner_start - 1].item {
            *end = inner_end;
        }
        entries.extend(scattered(MIN_RUN));
        let runs = build_runs(&entries);
        // ... the top level has MIN_RUN - 1 + 1 + MIN_RUN nodes.
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].start as usize, runs[0].end as usize), (0, entries.len()));
        assert_eq!((runs[1].start as usize, runs[1].end as usize), (inner_start, inner_end));
        check_run(&entries, &runs[0]);
        check_run(&entries, &runs[1]);

        let mut cursor = RunCursor::new(&runs);
        assert!(cursor.take(0).is_some());
        assert!(cursor.take(inner_start).is_some());
        // Jumping past a run (a culled subtree) must not hide later runs.
        let mut cursor = RunCursor::new(&runs);
        assert!(cursor.take(inner_start).is_some());
        assert!(cursor.take(entries.len()).is_none());
        let mut cursor = RunCursor::at(&runs, inner_start);
        assert!(cursor.take(inner_start).is_some());
    }

    #[test]
    fn malformed_lists_are_not_indexed() {
        let mut entries = scattered(MIN_RUN * 2);
        entries.push(Entry {
            bbox: Rect::new(0.0, 0.0, 10.0, 10.0),
            item: Item::PushClip { shape: Shape::Rect(Rect::new(0.0, 0.0, 10.0, 10.0)), rule: Fill::NonZero, end: 0 },
        });
        assert!(build_runs(&entries).is_empty());
    }
}
