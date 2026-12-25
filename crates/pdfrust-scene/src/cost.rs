//! Estimate of the Vello GPU resources an encoded region will need.
//!
//! Vello 0.12 sizes its intermediate GPU buffers with fixed constants
//! (`vello_encoding::config::BufferSizes::new`: 2^21 lines/segments/tiles,
//! 2^18 binning entries, 2^23 PTCL words of which 64 per target tile are
//! reserved up front, 2^20 blend-spill words: 256 per tile and layer nested
//! deeper than 4), packs every image of a scene into one atlas of at most
//! 8192 x 8192 pixels, and dispatches one workgroup per 256 path tags or
//! draw objects (at most 65535 per dispatch). A scene exceeding them is
//! rendered incompletely (usually blank) without any error. Callers that render dense
//! pages at low zoom must therefore split a region until the estimate fits;
//! see [`RegionCost::fits_vello`].

use pdfrust_core::kurbo::{Affine, Rect};

use crate::index::Plan;
use crate::list::{Brush, DisplayList, Entry, Item, Resolved, Shape, Slots, bbox_of, intersect, is_empty, overlaps, resolve};

/// Approximate GPU work for one encoded region.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RegionCost {
    /// Draw objects (fills, strokes, glyphs, images, clip/layer begin+end).
    pub draws: u64,
    /// Flattened line segments (Vello's `lines` buffer).
    pub lines: u64,
    /// 16x16 tiles allocated over path bounding boxes (Vello's `tiles` buffer).
    pub tiles: u64,
    /// Draw object × 256x256 bin incidences (Vello's `bin_data` buffer).
    pub bin_entries: u64,
    /// Path segments before flattening (lines, quads and cubics), the unit
    /// of `vello::Encoding::n_path_segments`.
    pub segments: u64,
    /// Words of Vello's per-tile command lists (`ptcl`), including the 64
    /// words reserved for every tile of the target.
    pub ptcl: u64,
    /// Tile × layer incidences of layers nested deeper than Vello's
    /// in-register blend stack (4): 256 words of `blend_spill` each.
    pub blend_spill_tiles: u64,
    /// Pixels of images (and CPU-sampled textures) the image atlas must hold.
    pub atlas_pixels: u64,
    /// Line × tile incidences (Vello's `seg_counts` and `segments` buffers):
    /// one per line, plus the tile borders the path's segments can cross.
    pub crossings: u64,
}

/// Vello's in-register blend stack depth (`BLEND_STACK_SPLIT`).
const BLEND_STACK_SPLIT: u32 = 4;
/// PTCL words reserved per target tile (`PTCL_INITIAL_ALLOC`).
const PTCL_INITIAL: u64 = 64;
/// PTCL words per drawn tile (a fill command and its colour, image or
/// gradient: 3 to 6), plus half an allocation chunk (256) per target tile.
const PTCL_PER_TILE: u64 = 6;
const PTCL_CHUNK_SLACK: u64 = 128;

impl RegionCost {
    /// Conservative budget (about half of Vello 0.12's fixed buffer sizes).
    pub fn fits_vello(&self) -> bool {
        self.lines <= 1 << 20
            && self.tiles <= 1 << 20
            && self.bin_entries <= 150_000
            && self.ptcl <= 3 << 21
            && self.blend_spill_tiles <= 3 << 10
            // The atlas packs rectangles: leave room for the waste.
            && self.atlas_pixels <= 40 << 20
            // Path tags (segments plus a few per path) and draw objects.
            && self.segments + 3 * self.draws <= 8 << 20
            && self.draws <= 8 << 20
    }

    /// Whether a quarter of Vello's fixed line, tile, segment and PTCL
    /// buffers is plenty as well (with the same margin as
    /// [`RegionCost::fits_vello`]): most pages, at 120 MB less GPU memory.
    pub fn fits_small(&self) -> bool {
        self.fits_vello()
            && self.lines <= 1 << 18
            && self.tiles <= 1 << 18
            && self.ptcl <= 3 << 19
            && self.crossings <= 3 << 17
    }

    fn add(&mut self, o: &RegionCost) {
        self.draws += o.draws;
        self.lines += o.lines;
        self.tiles += o.tiles;
        self.bin_entries += o.bin_entries;
        self.segments += o.segments;
        self.ptcl += o.ptcl;
        self.blend_spill_tiles += o.blend_spill_tiles;
        self.atlas_pixels += o.atlas_pixels;
        self.crossings += o.crossings;
    }
}

/// (flattened lines, path segments) of a shape drawn `device_size` px large.
fn path_lines(s: &Shape, device_size: f64) -> (u64, u64) {
    // Curves flatten into more segments the larger they appear.
    let per_curve = (device_size.max(1.0).sqrt() * 0.75).clamp(1.0, 16.0) as u64;
    match s {
        Shape::Rect(_) => (4, 4),
        Shape::Path(p) => {
            let (l, c) = p.segment_counts();
            (l + c * per_curve + 1, l + c + 1)
        }
    }
}

pub(crate) struct CostWalker<'s> {
    /// The page's deferred images (see `Item::Deferred`).
    slots: &'s Slots,
    pub(crate) cost: RegionCost,
    /// Device-space region (target), to clip tile estimates.
    device: Rect,
    /// When set, the segments of every top-level item are also spread over
    /// the grid cells its bounding box touches (`cols`, `rows`, cells).
    grid: Option<(u32, u32, Vec<f32>)>,
    /// Nesting of `list` calls (masks): only the outermost one fills the grid.
    depth: u32,
    /// Entries looked at (to verify that the index is used).
    pub(crate) visited: u64,
    /// Level of detail is on (`!lod::disabled()`, checked once).
    lod: bool,
    /// Candidate stack of the indexed sequences being walked.
    cands: Vec<u32>,
    /// Scratch bitset of `LeafRun::candidates` (all zeros between calls).
    bits: Vec<u64>,
    /// The brackets open at the current entry: true for a clip.
    open: Vec<bool>,
    /// Layers open at the current entry: groups (and masks), clips. The
    /// encoder adds one clip around everything (the region).
    groups: u32,
    clips: u32,
    /// Small images counted for the atlas already (by address): each is in
    /// the atlas once, however often it is drawn.
    atlas_images: rustc_hash::FxHashSet<usize>,
}

impl CostWalker<'static> {
    pub(crate) fn new(device: Rect) -> Self {
        Self::make(device, None)
    }

    /// A walker that also fills a `cols x rows` grid over `device`.
    pub(crate) fn with_grid(device: Rect, cols: u32, rows: u32) -> Self {
        let (cols, rows) = (cols.max(1), rows.max(1));
        Self::make(device, Some((cols, rows, vec![0.0; cols as usize * rows as usize])))
    }

    fn make(device: Rect, grid: Option<(u32, u32, Vec<f32>)>) -> Self {
        Self {
            slots: &[],
            cost: RegionCost::default(),
            device,
            grid,
            depth: 0,
            visited: 0,
            lod: !crate::lod::disabled(),
            cands: Vec::new(),
            bits: Vec::new(),
            open: Vec::new(),
            groups: 0,
            clips: 1,
            atlas_images: Default::default(),
        }
    }

    /// Count the page's `Item::Deferred` entries with `slots`.
    pub(crate) fn with_slots(self, slots: &Slots) -> CostWalker<'_> {
        let CostWalker { slots: _, cost, device, grid, depth, visited, lod, cands, bits, open, groups, clips, atlas_images } = self;
        CostWalker { slots, cost, device, grid, depth, visited, lod, cands, bits, open, groups, clips, atlas_images }
    }

}

impl CostWalker<'_> {
    /// Estimate with level of detail on or off (`EncodeOptions::lod`).
    pub(crate) fn with_lod(mut self, on: bool) -> Self {
        self.lod = on && !crate::lod::disabled();
        self
    }

    pub(crate) fn into_grid(self) -> Option<(u32, u32, Vec<f32>)> {
        self.grid
    }

    /// The cost of everything walked, with what the target itself takes
    /// (the PTCL words Vello reserves for each of its tiles).
    pub(crate) fn finish(self) -> RegionCost {
        let mut cost = self.cost;
        let d = self.device;
        let target_tiles = ((d.width().max(0.0) / 16.0).ceil() * (d.height().max(0.0) / 16.0).ceil()) as u64;
        cost.ptcl += target_tiles * (PTCL_INITIAL + PTCL_CHUNK_SLACK);
        cost
    }

    /// 16 x 16 tiles of the device box of `local_bbox` (clipped to the
    /// target), and of its outline only.
    fn tile_counts(&self, local_bbox: Rect, t: &Affine) -> (u64, u64) {
        let d = intersect(bbox_of(t, local_bbox), self.device);
        if is_empty(&d) {
            return (0, 0);
        }
        let (tw, th) = ((d.width() / 16.0).ceil() + 1.0, (d.height() / 16.0).ceil() + 1.0);
        let area = (tw * th) as u64;
        (area, area.min((2.0 * (tw + th)) as u64))
    }

    /// Count the line × tile incidences of a path of `lines` flattened
    /// lines and `segments` segments inside `local_bbox`: a segment crosses
    /// at most the tile borders its path's box spans.
    fn cross(&mut self, lines: u64, segments: u64, local_bbox: Rect, t: &Affine) {
        let d = intersect(bbox_of(t, local_bbox), self.device);
        if !is_empty(&d) {
            let borders = (d.width() + d.height()) / 16.0;
            self.cost.crossings += lines + (segments as f64 * borders).ceil() as u64;
        }
    }

    /// Blend-stack spill of a layer over `local_bbox` opened at the current
    /// nesting (`groups`, `clips` already include it). Vello skips the tiles
    /// a clip covers fully, so a clip only deepens the stack along its
    /// outline; a group (and a mask) over all of its area.
    fn layer_spill(&mut self, local_bbox: Rect, t: &Affine, is_clip: bool) {
        if self.groups + self.clips <= BLEND_STACK_SPLIT {
            return;
        }
        let (area, outline) = self.tile_counts(local_bbox, t);
        self.cost.blend_spill_tiles += if is_clip { outline } else { area };
    }

    /// Spread the segments counted since `before` over the cells that
    /// `bbox` (list space) touches.
    #[inline]
    fn spread(&mut self, before: u64, bbox: &Rect, t: &Affine) {
        if self.depth != 1 {
            return;
        }
        let added = self.cost.segments - before;
        let Some((cols, rows, cells)) = &mut self.grid else { return };
        if added == 0 {
            return;
        }
        let d = intersect(bbox_of(t, *bbox), self.device);
        if is_empty(&d) {
            return;
        }
        let (cols, rows) = (*cols as usize, *rows as usize);
        let fx = cols as f64 / self.device.width().max(1e-9);
        let fy = rows as f64 / self.device.height().max(1e-9);
        let cell = |v: f64, f: f64, n: usize| ((v * f).floor().max(0.0) as usize).min(n - 1);
        let (c0, c1) = (cell(d.x0 - self.device.x0, fx, cols), cell(d.x1 - self.device.x0, fx, cols));
        let (r0, r1) = (cell(d.y0 - self.device.y0, fy, rows), cell(d.y1 - self.device.y0, fy, rows));
        let share = added as f32 / ((c1 - c0 + 1) * (r1 - r0 + 1)) as f32;
        for r in r0..=r1 {
            for c in &mut cells[r * cols + c0..=r * cols + c1] {
                *c += share;
            }
        }
    }

    fn area(&mut self, local_bbox: Rect, t: &Affine) -> f64 {
        let d = intersect(bbox_of(t, local_bbox), self.device);
        if is_empty(&d) {
            return 0.0;
        }
        let tiles = ((d.width() / 16.0).ceil() + 1.0) * ((d.height() / 16.0).ceil() + 1.0);
        let bins = ((d.width() / 256.0).ceil() + 1.0) * ((d.height() / 256.0).ceil() + 1.0);
        self.cost.tiles += tiles as u64;
        self.cost.ptcl += tiles as u64 * PTCL_PER_TILE;
        self.cost.bin_entries += bins as u64;
        self.cost.draws += 1;
        d.width().max(d.height())
    }

    pub(crate) fn list(&mut self, list: &DisplayList, region: Rect, t: Affine) {
        if !overlaps(&list.bbox, &region) {
            return;
        }
        self.depth += 1;
        self.range(list, 0, list.entries.len(), region, t);
        self.depth -= 1;
    }

    /// Entries `lo..hi` of `list`. Brackets are descended into in place;
    /// an indexed sequence of sibling nodes is visited through its index
    /// (in no particular order: sums do not depend on it), recursing into
    /// the subtrees it returns.
    fn range(&mut self, list: &DisplayList, lo: usize, hi: usize, region: Rect, t: Affine) {
        let e = &list.entries;
        let mut runs = crate::index::RunCursor::at(&list.runs, lo);
        let mut i = lo;
        while i < hi {
            if let Some(run) = runs.take(i) {
                match run.plan(&region) {
                    Plan::Skip => {}
                    Plan::All => {
                        for j in run.nodes(e) {
                            self.node(list, j, region, t);
                        }
                    }
                    Plan::Index => {
                        // Drawing order is not needed for sums, but visiting
                        // the entries in ascending order is kinder to the
                        // cache than visiting them cell by cell (measured:
                        // deduplicating by cell ownership instead, without
                        // the bitset, made split estimates 25-45 % slower).
                        let base = self.cands.len();
                        run.candidates(e, &region, &mut self.bits, &mut self.cands);
                        let top = self.cands.len();
                        for k in base..top {
                            let j = self.cands[k] as usize;
                            self.node(list, j, region, t);
                        }
                        self.cands.truncate(base);
                    }
                }
                i = run.end as usize;
                continue;
            }
            self.visited += 1;
            let en = &e[i];
            match &en.item {
                Item::PushClip { end, .. } | Item::PushGroup { end, .. } => {
                    if !self.bracket(en, region, t) {
                        i = *end + 1;
                        continue;
                    }
                }
                Item::Pop => self.close_layer(),
                _ => {
                    let before = self.cost.segments;
                    self.leaf(list, en, region, t);
                    self.spread(before, &en.bbox, &t);
                }
            }
            i += 1;
        }
    }

    /// One node of an indexed sequence: a leaf, or a whole subtree.
    #[inline]
    fn node(&mut self, list: &DisplayList, j: usize, region: Rect, t: Affine) {
        self.visited += 1;
        let en = &list.entries[j];
        if crate::index::is_bracket(en) {
            if self.bracket(en, region, t) {
                self.range(list, j + 1, crate::index::node_end(&list.entries, j), region, t);
            }
        } else {
            let before = self.cost.segments;
            self.leaf(list, en, region, t);
            self.spread(before, &en.bbox, &t);
        }
    }

    /// The layer of the innermost open bracket ends (its `Pop`).
    fn close_layer(&mut self) {
        match self.open.pop() {
            Some(true) => self.clips = self.clips.saturating_sub(1),
            Some(false) => self.groups = self.groups.saturating_sub(1),
            None => {}
        }
    }

    /// Cost of opening the clip or group `en`; false when its subtree
    /// misses `region` (nothing counted).
    fn bracket(&mut self, en: &Entry, region: Rect, t: Affine) -> bool {
        if !overlaps(&en.bbox, &region) {
            return false;
        }
        let before = self.cost.segments;
        match &en.item {
            Item::PushClip { shape, .. } => {
                let size = self.area(en.bbox, &t);
                let (lines, segments) = path_lines(shape, size);
                self.cost.lines += lines;
                self.cost.segments += segments;
                self.cross(lines, segments, en.bbox, &t);
                self.cost.draws += 1;
                self.clips += 1;
                self.open.push(true);
                self.layer_spill(en.bbox, &t, true);
            }
            Item::PushGroup { mask, .. } => {
                self.area(en.bbox, &t);
                self.cost.lines += 4;
                self.cost.segments += 4;
                self.cross(4, 4, en.bbox, &t);
                self.cost.draws += 1;
                self.groups += 1;
                self.open.push(false);
                self.layer_spill(en.bbox, &t, false);
                if let Some(m) = mask {
                    self.area(en.bbox, &t);
                    // The mask layer is one more level, over the group.
                    self.groups += 1;
                    self.layer_spill(en.bbox, &t, false);
                    self.list(&m.list, intersect(region, en.bbox), t);
                    self.groups -= 1;
                }
            }
            _ => {}
        }
        self.spread(before, &en.bbox, &t);
        true
    }

    /// Cost of one leaf item, if it overlaps `region`.
    fn leaf(&mut self, list: &DisplayList, en: &Entry, region: Rect, t: Affine) {
        if !overlaps(&en.bbox, &region) {
            return;
        }
        match &en.item {
            Item::Fill { shape, brush, .. } | Item::Stroke { shape, brush, .. } => {
                let size = self.area(en.bbox, &t);
                // A solid fill smaller than a pixel is encoded as a rectangle
                // (see `lod`).
                let solid = matches!(brush, Brush::Solid(_));
                let fill = matches!(en.item, Item::Fill { .. });
                if fill && solid && self.lod && crate::lod::extent(&t, &en.bbox) < crate::lod::SHAPE_PX {
                    self.cost.lines += 4;
                    self.cost.segments += 5;
                    self.cost.crossings += 8;
                    return;
                }
                let (mut l, mut s) = path_lines(shape, size);
                // A long path mostly outside the region is encoded with only
                // the subpaths that reach it (`encode::cull_subpaths`).
                if let (true, Shape::Path(p)) = (solid, shape) {
                    let dashed = matches!(&en.item, Item::Stroke { style, .. } if !list.strokes[*style as usize].dash_pattern.is_empty());
                    if !dashed && crate::encode::cull_worth(p.len(), &en.bbox, &region) {
                        let f = crate::encode::cull_fraction(&en.bbox, &region);
                        l = ((l as f64 * f).ceil() as u64).max(4);
                        s = ((s as f64 * f).ceil() as u64).max(2);
                    }
                }
                if let Item::Stroke { style, .. } = &en.item {
                    // Vello widens strokes on the GPU: twice the lines, but
                    // no more path segments than the path has (plus caps).
                    l = l * 2 + 8;
                    s += 2;
                    if !list.strokes[*style as usize].dash_pattern.is_empty() {
                        l *= 4;
                        s *= 4;
                    }
                }
                self.cost.lines += l;
                self.cost.segments += s;
                // (Both sides of a stroke.)
                let sides = if fill { 1 } else { 2 };
                self.cross(l, s * sides, en.bbox, &t);
                self.brush(brush, en.bbox, region, t);
            }
            Item::Glyphs { glyphs, brush } => {
                let small = matches!(brush, Brush::Solid(_)) && self.lod;
                let all_inside = crate::encode::contains(&region, &en.bbox);
                for g in glyphs {
                    if all_inside || overlaps(&g.bbox, &region) {
                        let size = self.area(g.bbox, &t);
                        if small && crate::lod::extent(&t, &g.bbox) < crate::lod::GLYPH_PX {
                            self.cost.lines += 4;
                            self.cost.segments += 5;
                            self.cost.crossings += 8;
                            continue;
                        }
                        let per_curve = (size.max(1.0).sqrt() * 0.75).clamp(1.0, 16.0) as u64;
                        let n = g.outline.path.elements().len() as u64;
                        self.cost.lines += n * per_curve;
                        self.cost.segments += n;
                        // (A segment of a glyph spans half of it at most, on average.)
                        self.cross(n * per_curve, n.div_ceil(2), g.bbox, &t);
                    }
                }
                self.brush(brush, en.bbox, region, t);
            }
            Item::Image { image, .. } => self.image(en, t, Some(image)),
            Item::Deferred { slot, transform, placeholder } => match resolve(self.slots, *slot, transform, placeholder) {
                Resolved::Image(image, _) => self.image(en, t, Some(image)),
                Resolved::Placeholder(p) => self.leaf(list, p, region, t),
            },
            Item::PushClip { .. } | Item::PushGroup { .. } | Item::Pop => {}
        }
    }

    fn image(&mut self, en: &Entry, t: Affine, image: Option<&crate::image::ImageRes>) {
        self.area(en.bbox, &t);
        self.cost.lines += 4;
        self.cost.segments += 4;
        self.cross(4, 4, en.bbox, &t);
        let Some(image) = image else { return };
        let px = image.width as u64 * image.height as u64;
        if image.is_small() {
            // Handed to Vello whole (or a smaller mip level), once.
            if self.atlas_images.insert(image as *const _ as usize) {
                self.cost.atlas_pixels += px;
            }
        } else {
            // Cropped to the visible part at about device resolution.
            let d = intersect(bbox_of(&t, en.bbox), self.device);
            if !is_empty(&d) {
                let visible = ((d.width() + 4.0) * (d.height() + 4.0)) as u64;
                self.cost.atlas_pixels += visible.min(px);
            }
        }
    }

    /// Atlas pixels of a CPU-sampled texture over `local_bbox`.
    fn texture(&mut self, local_bbox: Rect, t: &Affine, max_edge: f64) {
        let d = intersect(bbox_of(t, local_bbox), self.device);
        if !is_empty(&d) {
            self.cost.atlas_pixels += (d.width().ceil().min(max_edge) * d.height().ceil().min(max_edge)) as u64;
        }
    }

    fn brush(&mut self, brush: &Brush, bbox: Rect, region: Rect, t: Affine) {
        if let Brush::Shading { .. } = brush {
            self.texture(intersect(bbox, region), &t, 4096.0);
        }
        if let Brush::Tiling(cell) = brush {
            let area = intersect(bbox, region);
            if is_empty(&area) || cell.matrix.determinant().abs() < 1e-12 {
                return;
            }
            let pa = cell.matrix.inverse().transform_rect_bbox(area);
            let (xs, ys) = (cell.x_step.abs().max(1e-6), cell.y_step.abs().max(1e-6));
            let copies = ((pa.width() / xs).ceil() + 1.0) * ((pa.height() / ys).ceil() + 1.0);
            if copies > crate::encode::MAX_TILING_COPIES as f64 {
                // Encoded as one CPU-rasterized repeating image (one period
                // of at most 2048 x 2048 pixels in the atlas).
                self.area(area, &t);
                self.cost.lines += 4;
                self.cost.segments += 4;
                self.cross(4, 4, area, &t);
                let m = (t * cell.matrix).as_coeffs();
                let period = (xs * m[0].hypot(m[1])).min(2048.0) * (ys * m[2].hypot(m[3])).min(2048.0);
                self.cost.atlas_pixels += period.max(1.0) as u64;
                return;
            }
            let mut sub = CostWalker::new(Rect::new(f64::MIN / 4.0, f64::MIN / 4.0, f64::MAX / 4.0, f64::MAX / 4.0));
            sub.list(&cell.list, cell.list.bbox, t * cell.matrix);
            let c = sub.cost;
            let n = copies.min(20_000.0) as u64;
            self.cost.add(&RegionCost {
                draws: c.draws * n,
                lines: c.lines * n,
                tiles: c.tiles * n,
                bin_entries: c.bin_entries * n,
                segments: c.segments * n,
                ptcl: c.ptcl * n,
                blend_spill_tiles: 0,
                // The same images in every copy.
                atlas_pixels: c.atlas_pixels,
                crossings: c.crossings * n,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The small buffers are a quarter of the full ones: any one estimate
    /// past its share, or a region too large for Vello at all, needs the
    /// full ones.
    #[test]
    fn small_buffers_only_for_light_regions() {
        let light = RegionCost { lines: 1 << 18, tiles: 1 << 18, ptcl: 3 << 19, crossings: 3 << 17, ..Default::default() };
        assert!(light.fits_small() && light.fits_vello());
        for dense in [
            RegionCost { lines: light.lines + 1, ..light },
            RegionCost { tiles: light.tiles + 1, ..light },
            RegionCost { ptcl: light.ptcl + 1, ..light },
            RegionCost { crossings: light.crossings + 1, ..light },
        ] {
            assert!(!dense.fits_small() && dense.fits_vello(), "{dense:?}");
        }
        assert!(!RegionCost { atlas_pixels: 41 << 20, ..Default::default() }.fits_small());
    }
}
