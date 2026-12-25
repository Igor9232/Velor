//! The display list: owned, immutable, `Send + Sync`, with conservative
//! page-space bounding boxes on every item and subtree.

use std::sync::{Arc, OnceLock, Weak};

use hayro_interpret::BlendMode as PdfBlend;
use hayro_interpret::hayro_syntax::object::ObjectIdentifier;
use hayro_interpret::pattern::ShadingPattern;
use pdfrust_core::kurbo::{Affine, BezPath, PathEl, Point, Rect, Stroke};
use pdfrust_core::peniko::{Color, Fill, Gradient, ImageData};
use pdfrust_core::vello::Scene;
use pdfrust_core::{CostGrid, PageContent, Preflight};

use crate::cost::RegionCost;
use crate::encode::EncodeOptions;
use crate::image::ImageRes;
use crate::index::LeafRun;
use crate::path::{CompactPath, PathArena};
use crate::record::{DecodedImage, DeferredSlot, ImageMap};
use crate::Document;

/// "Nothing" bounding box: unions as identity, overlaps nothing.
pub(crate) const EMPTY: Rect = Rect {
    x0: f64::INFINITY,
    y0: f64::INFINITY,
    x1: f64::NEG_INFINITY,
    y1: f64::NEG_INFINITY,
};

#[inline]
pub(crate) fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.x0 <= b.x1 && b.x0 <= a.x1 && a.y0 <= b.y1 && b.y0 <= a.y1
}

#[inline]
pub(crate) fn union(a: Rect, b: Rect) -> Rect {
    Rect::new(a.x0.min(b.x0), a.y0.min(b.y0), a.x1.max(b.x1), a.y1.max(b.y1))
}

#[inline]
pub(crate) fn intersect(a: Rect, b: Rect) -> Rect {
    Rect::new(a.x0.max(b.x0), a.y0.max(b.y0), a.x1.min(b.x1), a.y1.min(b.y1))
}

/// `t.transform_rect_bbox(r)`, with a fast path for transforms without
/// rotation or shear (the usual page transforms); the same values.
#[inline]
pub(crate) fn bbox_of(t: &Affine, r: Rect) -> Rect {
    let c = t.as_coeffs();
    if c[1] == 0.0 && c[2] == 0.0 {
        let (x0, x1) = (c[0] * r.x0 + c[4], c[0] * r.x1 + c[4]);
        let (y0, y1) = (c[3] * r.y0 + c[5], c[3] * r.y1 + c[5]);
        Rect::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    } else {
        t.transform_rect_bbox(r)
    }
}

#[inline]
pub(crate) fn is_empty(r: &Rect) -> bool {
    !(r.x0 <= r.x1 && r.y0 <= r.y1)
}

/// Geometry of a fill, stroke or clip. A path lives in the [`PathArena`]
/// of the list holding the item.
#[derive(Clone, Copy)]
pub(crate) enum Shape {
    Rect(Rect),
    Path(CompactPath),
}

impl Shape {
    pub(crate) fn bounds(&self, paths: &PathArena) -> Rect {
        match self {
            Shape::Rect(r) => r.abs(),
            Shape::Path(p) => paths.get(p).bounds(),
        }
    }
}

/// Control-point bounding box (conservative, cheaper than the exact one).
pub(crate) fn path_bounds(p: &BezPath) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    let mut add = |q: &pdfrust_core::kurbo::Point| {
        x0 = x0.min(q.x);
        y0 = y0.min(q.y);
        x1 = x1.max(q.x);
        y1 = y1.max(q.y);
    };
    for el in p.elements() {
        match el {
            PathEl::MoveTo(a) | PathEl::LineTo(a) => add(a),
            PathEl::QuadTo(a, b) => {
                add(a);
                add(b);
            }
            PathEl::CurveTo(a, b, c) => {
                add(a);
                add(b);
                add(c);
            }
            PathEl::ClosePath => {}
        }
    }
    Rect::new(x0, y0, x1, y1)
}

/// How a shape is painted.
pub(crate) enum Brush {
    Solid(Color),
    /// A native gradient; `transform` maps gradient space to list space.
    Gradient(Box<GradientBrush>),
    /// A shading Vello cannot express; sampled on the CPU per encoded region.
    /// `pattern.matrix` maps shading space to list space.
    Shading { pattern: Arc<ShadingPattern>, clip: Option<Arc<BezPath>> },
    /// A tiling pattern, replayed as vector copies of its cell.
    Tiling(Arc<TilingCell>),
}

pub(crate) struct GradientBrush {
    pub(crate) gradient: Gradient,
    /// Gradient space → list space.
    pub(crate) transform: Affine,
    pub(crate) clip: Option<Arc<BezPath>>,
}

/// A recorded tiling-pattern cell.
pub(crate) struct TilingCell {
    /// Cell content in pattern space (includes the clip to `bbox`).
    pub(crate) list: DisplayList,
    pub(crate) bbox: Rect,
    pub(crate) x_step: f64,
    pub(crate) y_step: f64,
    /// Pattern space → list space.
    pub(crate) matrix: Affine,
    pub(crate) opacity: f32,
    /// Pattern periods rasterized on the CPU (see `Encoder::tiling_raster`),
    /// most recent first, by pixel size: a cache, not content.
    pub(crate) rasters: parking_lot::Mutex<Vec<ImageData>>,
}

/// Raster periods kept per tiling cell (one per zoom level in use).
const TILING_RASTERS: usize = 2;

impl TilingCell {
    /// The rasterized period of `w x h` pixels, if one was made before.
    pub(crate) fn cached_raster(&self, w: u32, h: u32) -> Option<ImageData> {
        let mut r = self.rasters.lock();
        let k = r.iter().position(|i| i.width == w && i.height == h)?;
        let image = r.remove(k);
        r.insert(0, image.clone());
        Some(image)
    }

    pub(crate) fn cache_raster(&self, image: ImageData) {
        let mut r = self.rasters.lock();
        r.retain(|i| (i.width, i.height) != (image.width, image.height));
        r.insert(0, image);
        r.truncate(TILING_RASTERS);
    }
}

/// A glyph outline (glyph space), shared by all its instances, with what
/// encoding needs to know about it precomputed.
pub(crate) struct Outline {
    pub(crate) path: BezPath,
    /// Control-point bounding box.
    pub(crate) bbox: Rect,
    /// [`crate::lod::enclosed_area`] of `path`.
    pub(crate) area: f64,
}

impl Outline {
    pub(crate) fn new(path: BezPath) -> Self {
        let bbox = path_bounds(&path);
        let area = crate::lod::enclosed_area(path.elements().iter().copied());
        Self { path, bbox, area }
    }
}

pub(crate) struct GlyphInstance {
    pub(crate) outline: Arc<Outline>,
    /// Glyph space → list space.
    pub(crate) transform: Affine,
    pub(crate) bbox: Rect,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MaskKind {
    Luminosity,
    Alpha,
}

/// A recorded soft mask. Its content lives in the same space as the list
/// containing the group that uses it.
pub(crate) struct Mask {
    pub(crate) kind: MaskKind,
    pub(crate) list: DisplayList,
    /// Backdrop colour of a luminosity mask (`/BC`), `None` when black.
    pub(crate) background: Option<Color>,
    /// The mask's transfer function (`/TR`) inverts it (a luminosity mask
    /// only): the mask is `1 - luminosity` of the group over its backdrop.
    pub(crate) invert: bool,
}

pub(crate) enum Item {
    Fill { shape: Shape, transform: Affine, rule: Fill, brush: Brush },
    /// `style` indexes the list's `strokes`.
    Stroke { shape: Shape, transform: Affine, style: u32, brush: Brush, min_width: f32 },
    Glyphs { glyphs: Vec<GlyphInstance>, brush: Brush },
    /// `transform` maps image pixel space (0..w, 0..h) to list space.
    Image { image: Arc<ImageRes>, transform: Affine },
    /// A large image a draft left out (top-level lists only): drawn as the
    /// image in slot `slot` of the page (see [`PageList`]) once that is
    /// filled, i.e. exactly as `Image { image, transform: transform *
    /// scale(image scale) }` would be; until then as `placeholder` (a grey
    /// fill with the same bounding box as this entry).
    Deferred { slot: u32, transform: Affine, placeholder: Box<Entry> },
    /// Clip shape in list space. `end` is the index of the matching `Pop`.
    PushClip { shape: Shape, rule: Fill, end: usize },
    PushGroup { opacity: f32, blend: PdfBlend, mask: Option<Arc<Mask>>, end: usize },
    Pop,
}

pub(crate) struct Entry {
    /// List-space bounding box; for `Push*` the bbox of the whole subtree.
    pub(crate) bbox: Rect,
    pub(crate) item: Item,
}

/// The decoded images of a page's [`Item::Deferred`] entries, by slot:
/// `None` in a draft (placeholders are drawn), all `Some` in the page that
/// completes it. The display list itself is shared by both.
pub(crate) type Slots = [Option<DecodedImage>];

/// What an [`Item::Deferred`] entry draws, given the page's slots.
pub(crate) enum Resolved<'a> {
    /// `Item::Image { image, transform }`.
    Image(&'a Arc<ImageRes>, Affine),
    /// The placeholder entry.
    Placeholder(&'a Entry),
}

#[inline]
pub(crate) fn resolve<'a>(slots: &'a Slots, slot: u32, transform: &Affine, placeholder: &'a Entry) -> Resolved<'a> {
    match slots.get(slot as usize) {
        Some(Some((image, (sx, sy)))) => Resolved::Image(image, image_transform(*transform, *sx, *sy)),
        _ => Resolved::Placeholder(placeholder),
    }
}

/// The transform of a decoded image drawn with `transform` (image unit
/// square) and decode scale `(sx, sy)`: what the recorder stores in
/// `Item::Image`.
#[inline]
pub(crate) fn image_transform(transform: Affine, sx: f64, sy: f64) -> Affine {
    transform * Affine::scale_non_uniform(sx, sy)
}

/// The bounding box the recorder gives an image entry.
#[inline]
pub(crate) fn image_bbox(image: &ImageRes, transform: &Affine) -> Rect {
    transform.transform_rect_bbox(Rect::new(0.0, 0.0, image.width as f64, image.height as f64))
}

/// A flat list of items with bracketed push/pop subtrees.
pub(crate) struct DisplayList {
    pub(crate) entries: Vec<Entry>,
    pub(crate) bbox: Rect,
    /// Heap bytes held by entries (excluding images, which are counted per page).
    pub(crate) bytes: usize,
    /// Spatial index over long runs of sibling leaves, sorted by start.
    pub(crate) runs: Vec<LeafRun>,
    /// Verbs and points of the paths of `entries`.
    pub(crate) paths: PathArena,
    /// The distinct stroke styles of `entries`.
    pub(crate) strokes: Vec<Stroke>,
    /// The optional content groups the recording asked about, sorted (see
    /// `layers.rs`; top-level page lists only).
    pub(crate) oc_deps: Arc<[ObjectIdentifier]>,
    /// The `PushClip` brackets that hold a `NoZoom` annotation (entry
    /// index, ascending) and the anchor it keeps its size about.
    pub(crate) nozoom: Vec<(usize, Point)>,
}

impl DisplayList {
    pub(crate) fn new(entries: Vec<Entry>, paths: PathArena, strokes: Vec<Stroke>) -> Self {
        let mut bbox = EMPTY;
        let mut bytes = entries.capacity() * std::mem::size_of::<Entry>()
            + paths.bytes()
            + strokes.capacity() * std::mem::size_of::<Stroke>();
        let mut depth = 0usize;
        // Tiling cells and masks are shared by every entry that uses them:
        // count each once.
        let mut shared = rustc_hash::FxHashSet::<usize>::default();
        let mut once = |ptr: usize, b: usize| if shared.insert(ptr) { b } else { 0 };
        let mut brush_bytes = |b: &Brush, mask: Option<&Arc<Mask>>| match (b, mask) {
            (_, Some(m)) => once(Arc::as_ptr(m) as usize, m.list.bytes),
            (Brush::Tiling(c), None) => once(Arc::as_ptr(c) as usize, c.list.bytes),
            _ => 0,
        };
        let none = Brush::Solid(Color::TRANSPARENT);
        for e in &entries {
            if depth == 0 && !matches!(e.item, Item::Pop) {
                bbox = union(bbox, e.bbox);
            }
            match &e.item {
                Item::PushClip { .. } | Item::PushGroup { .. } => depth += 1,
                Item::Pop => depth = depth.saturating_sub(1),
                _ => {}
            }
            bytes += match &e.item {
                Item::Fill { brush, .. } | Item::Stroke { brush, .. } => brush_bytes(brush, None),
                Item::Glyphs { glyphs, brush } => {
                    glyphs.capacity() * std::mem::size_of::<GlyphInstance>() + brush_bytes(brush, None)
                }
                Item::PushGroup { mask: Some(m), .. } => brush_bytes(&none, Some(m)),
                Item::Deferred { .. } => std::mem::size_of::<Entry>(),
                _ => 0,
            };
        }
        let runs = crate::index::build_runs(&entries);
        bytes += runs.iter().map(|r| r.bytes()).sum::<usize>();
        Self { entries, bbox, bytes, runs, paths, strokes, oc_deps: Arc::new([]), nozoom: Vec::new() }
    }

    pub(crate) fn set_oc_deps(&mut self, ids: Vec<ObjectIdentifier>) {
        self.oc_deps = ids.into();
    }

    /// The anchor of the `NoZoom` annotation whose bracket starts at entry `i`.
    #[inline]
    pub(crate) fn nozoom_anchor(&self, i: usize) -> Option<Point> {
        if self.nozoom.is_empty() {
            return None;
        }
        self.nozoom.binary_search_by_key(&i, |n| n.0).ok().map(|k| self.nozoom[k].1)
    }

    /// The union of what is drawn, clipped to `page` and to the clips it
    /// is drawn in; solid fills covering (nearly) the whole page
    /// (backgrounds) and invisible groups are left out. `None` if nothing
    /// is left.
    pub(crate) fn visible_bounds(&self, page: Rect) -> Option<Rect> {
        /// Share of the page width and height a fill must cover to count
        /// as its background.
        const BACKGROUND: f64 = 0.97;
        let is_background = |e: &Entry| match &e.item {
            Item::Fill { brush: Brush::Solid(_), .. } => {
                let c = intersect(e.bbox, page);
                !is_empty(&c) && c.width() >= page.width() * BACKGROUND && c.height() >= page.height() * BACKGROUND
            }
            _ => false,
        };
        let mut acc = EMPTY;
        // Open brackets: (index of their `Pop`, clip outside them).
        let mut clips: Vec<(usize, Rect)> = Vec::new();
        let mut clip = page;
        let mut i = 0;
        while i < self.entries.len() {
            let e = &self.entries[i];
            match &e.item {
                Item::PushClip { shape, end, .. } => {
                    clips.push((*end, clip));
                    clip = intersect(clip, shape.bounds(&self.paths));
                }
                Item::PushGroup { opacity, end, .. } => {
                    if *opacity <= 0.0 && *end > i {
                        i = *end + 1;
                        continue;
                    }
                    clips.push((*end, clip));
                }
                Item::Pop => {
                    if let Some((_, outer)) = clips.pop() {
                        clip = outer;
                    }
                }
                _ => {
                    if !is_background(e) {
                        let b = intersect(e.bbox, clip);
                        if !is_empty(&b) {
                            acc = union(acc, b);
                        }
                    }
                }
            }
            i += 1;
        }
        let out = intersect(acc, page);
        (!is_empty(&out) && (out.width() > 0.0 || out.height() > 0.0)).then_some(out)
    }

    /// Visit every image referenced (including inside masks and patterns).
    pub(crate) fn for_each_image(&self, f: &mut dyn FnMut(&Arc<ImageRes>)) {
        for e in &self.entries {
            match &e.item {
                Item::Image { image, .. } => f(image),
                Item::PushGroup { mask: Some(m), .. } => m.list.for_each_image(f),
                Item::Fill { brush: Brush::Tiling(c), .. }
                | Item::Stroke { brush: Brush::Tiling(c), .. }
                | Item::Glyphs { brush: Brush::Tiling(c), .. } => c.list.for_each_image(f),
                _ => {}
            }
        }
    }
}

/// Statistics about a loaded page (for the CLI / HUD).
#[derive(Debug, Clone, Copy, Default)]
pub struct PageStats {
    pub items: usize,
    pub glyphs: usize,
    pub images: usize,
    pub image_pixels: u64,
    pub list_bytes: usize,
    /// Draft only: large images left out, and their pixels.
    pub deferred_images: usize,
    pub deferred_pixels: u64,
    /// Bytes of image pixels (all mip levels), and how many of them live in
    /// mapped temporary files instead of on the heap.
    pub image_bytes: usize,
    pub mapped_image_bytes: usize,
}

/// What a draft needs to become the complete page (see [`PageList::refined`]).
#[derive(Clone)]
pub(crate) struct Refiner {
    pub(crate) doc: Weak<Document>,
    pub(crate) index: usize,
    /// Images already decoded for the draft; reused by the complete page
    /// when it has to be recorded again.
    pub(crate) images: ImageMap,
    /// The images the draft left out, by slot.
    pub(crate) deferred: Vec<DeferredSlot>,
    /// The page must be recorded again to be completed (an image without a
    /// handle, or a placeholder that was not recorded), instead of filling
    /// the slots of the draft's list.
    pub(crate) rerecord: bool,
    /// Whether this page already shows low-resolution previews (see
    /// `Document::refine`); then refining gives the complete page.
    pub(crate) preview: bool,
    /// The complete decodes started when the previews were made, kept
    /// alive here until the complete page takes them (see `Prefetch`).
    pub(crate) prefetch: Option<Arc<crate::Prefetch>>,
}

/// The interpreted content of one page.
pub struct PageList {
    /// Shared by a draft and the page that completes it.
    list: Arc<DisplayList>,
    /// The images of the list's `Item::Deferred` entries (see [`Slots`]).
    slots: Vec<Option<DecodedImage>>,
    page_rect: Rect,
    images: Vec<Arc<ImageRes>>,
    stats: PageStats,
    /// `Some` for a draft: large images are placeholders.
    refiner: Option<Refiner>,
    /// How `encode_region` encodes (see [`PageList::encode_region_with`]).
    opts: EncodeOptions,
    /// [`PageList::visible_bounds`], once computed.
    bounds: OnceLock<Option<Rect>>,
}

impl PageList {
    pub(crate) fn new(list: DisplayList, page_rect: Rect) -> Self {
        Self::with_slots(Arc::new(list), Vec::new(), page_rect)
    }

    /// The page drawing `list` with the deferred images in `slots`.
    pub(crate) fn with_slots(list: Arc<DisplayList>, slots: Vec<Option<DecodedImage>>, page_rect: Rect) -> Self {
        let mut seen = rustc_hash::FxHashSet::default();
        let mut images = Vec::new();
        list.for_each_image(&mut |img| {
            if seen.insert(Arc::as_ptr(img) as usize) {
                images.push(img.clone());
            }
        });
        for (img, _) in slots.iter().flatten() {
            if seen.insert(Arc::as_ptr(img) as usize) {
                images.push(img.clone());
            }
        }
        let glyphs = list
            .entries
            .iter()
            .map(|e| match &e.item {
                Item::Glyphs { glyphs, .. } => glyphs.len(),
                _ => 0,
            })
            .sum();
        let stats = PageStats {
            items: list.entries.len(),
            glyphs,
            images: images.len(),
            image_pixels: images.iter().map(|i| i.width as u64 * i.height as u64).sum(),
            list_bytes: list.bytes,
            deferred_images: 0,
            deferred_pixels: 0,
            image_bytes: images.iter().map(|i| i.byte_size()).sum(),
            mapped_image_bytes: images.iter().map(|i| i.mapped_bytes()).sum(),
        };
        Self { list, slots, page_rect, images, stats, refiner: None, opts: EncodeOptions::default(), bounds: OnceLock::new() }
    }

    /// This page encoded with `opts` by `encode_region`.
    pub(crate) fn with_encode_options(mut self, opts: EncodeOptions) -> Self {
        self.opts = opts;
        self
    }

    /// The same page for another view of its document (`doc`, which
    /// completes it if it is a draft), encoded with `opts`: shares the
    /// display list and the images.
    pub(crate) fn for_view(&self, doc: Weak<Document>, opts: EncodeOptions) -> PageList {
        PageList {
            list: self.list.clone(),
            slots: self.slots.clone(),
            page_rect: self.page_rect,
            images: self.images.clone(),
            stats: self.stats,
            refiner: self.refiner.clone().map(|r| Refiner { doc, ..r }),
            opts,
            bounds: self.bounds.clone(),
        }
    }

    /// The optional content groups this page recording asked about (it
    /// looks the same in every view in which they have the same visibility).
    pub(crate) fn oc_deps(&self) -> &[ObjectIdentifier] {
        &self.list.oc_deps
    }

    /// How `encode_region` encodes this page.
    pub fn encode_options(&self) -> EncodeOptions {
        self.opts
    }

    /// The bounding box of the visible content of the page in page space:
    /// what is drawn, clipped to the page box and to its clips, without a
    /// background that fills the whole page. `None` for a blank page.
    /// Computed once (one walk of the list). For a draft, deferred images
    /// count with their placeholders (same boxes).
    pub fn visible_bounds(&self) -> Option<Rect> {
        *self.bounds.get_or_init(|| self.list.visible_bounds(self.page_rect))
    }

    pub(crate) fn with_refiner(mut self, refiner: Refiner) -> Self {
        self.stats.deferred_images = refiner.deferred.len();
        self.stats.deferred_pixels = refiner.deferred.iter().map(|d| d.pixels).sum();
        if self.slots.len() != refiner.deferred.len() {
            self.slots = vec![None; refiner.deferred.len()];
        }
        self.refiner = Some(refiner);
        self
    }

    /// The display list (shared with the draft or the completed page).
    pub(crate) fn display_list(&self) -> &Arc<DisplayList> {
        &self.list
    }

    /// Whether large images of this page are still placeholders.
    pub fn is_draft(&self) -> bool {
        self.refiner.is_some()
    }

    /// The complete page of a draft: decodes the deferred images (in
    /// parallel, through the handles the draft captured) and returns a page
    /// that shares this draft's display list with the images in its slots,
    /// without interpreting the page again (see `Document::refine` for the
    /// cases that still record it again). Never a draft. `None` if this is
    /// not a draft, the document is gone or the page failed to interpret.
    pub fn refined(&self) -> Option<Arc<PageList>> {
        let r = self.refiner.as_ref()?;
        let doc = r.doc.upgrade()?;
        let page = doc.refine(self, r, true)?;
        Some(self.adopt(&doc, r.index, page))
    }

    /// A page refined from this one: encoded the same way, remembered by
    /// the view of the document.
    fn adopt(&self, doc: &Document, index: usize, mut page: Arc<PageList>) -> Arc<PageList> {
        match Arc::get_mut(&mut page) {
            Some(p) => p.opts = self.opts,
            None => page = Arc::new(page.for_view(Weak::new(), self.opts)),
        }
        doc.view.memo.note(index, &page);
        page
    }

    /// The complete page of a draft, without an intermediate preview stage
    /// (what [`refined`](Self::refined) eventually gives).
    pub fn refined_complete(&self) -> Option<Arc<PageList>> {
        let r = self.refiner.as_ref()?;
        let doc = r.doc.upgrade()?;
        let page = doc.refine(self, r, false)?;
        Some(self.adopt(&doc, r.index, page))
    }

    /// Whether this draft shows low-resolution previews of its large images
    /// (its [`refined`](Self::refined) page is the complete one).
    pub fn is_preview(&self) -> bool {
        self.refiner.as_ref().is_some_and(|r| r.preview)
    }

    pub fn stats(&self) -> PageStats {
        self.stats
    }

    /// Bounding box of all content in page space.
    pub fn content_bounds(&self) -> Rect {
        self.list.bbox
    }

    /// Like `encode_region`, but also reports how many image pixels were
    /// handed to the scene (for verifying per-tile image cropping).
    pub fn encode_region_stats(&self, scene: &mut Scene, region: Rect, transform: Affine) -> EncodeStats {
        self.encode_region_with(scene, region, transform, &self.opts)
    }

    /// `encode_region` with `opts` instead of [`PageList::encode_options`]
    /// (the same display list: changing them needs no interpretation).
    pub fn encode_region_with(&self, scene: &mut Scene, region: Rect, transform: Affine, opts: &EncodeOptions) -> EncodeStats {
        let mut stats = EncodeStats::default();
        let requested = region;
        let region = intersect(region, self.page_rect);
        if !(is_empty(&region) || region.width() <= 0.0 || region.height() <= 0.0) {
            self.encode_inner(scene, requested, region, transform, opts, &mut stats);
        }
        // Work around a Vello 0.12 bug: a scene without any image/gradient
        // ("patches") resizes the persistent image atlas to 1x1, discarding its
        // contents while the image cache still believes earlier images are
        // resident, so they vanish from later renders. One invisible 1x1 image
        // (outside the target) keeps the atlas alive.
        if scene.encoding().resources.patches.is_empty() {
            crate::encode::atlas_keepalive(scene);
        }
        stats
    }

    /// `requested`: the region asked for (the target), `region`: its part
    /// inside the page.
    fn encode_inner(
        &self,
        scene: &mut Scene,
        requested: Rect,
        region: Rect,
        transform: Affine,
        opts: &EncodeOptions,
        stats: &mut EncodeStats,
    ) {
        let mut enc = crate::encode::Encoder::new(scene, stats).with_slots(&self.slots).with_options(opts);
        // Recoloured: the paper under the content (the one of the caller is white).
        enc.paper(region, transform);
        // Content outside the visible page box must not leak into tiles that
        // extend past the page edge. A target inside the page needs no clip.
        let contains = crate::encode::contains;
        let needs_clip = !contains(&self.page_rect, &self.list.bbox) && !contains(&self.page_rect, &requested);
        if needs_clip {
            enc.push_root_clip(self.page_rect, transform);
        }
        enc.encode_list(&self.list, region, transform);
        if needs_clip {
            enc.pop_root_clip();
        }
    }

    /// The images the list's `Item::Deferred` entries draw in a complete
    /// page: its slots, or none for a draft (whose slots are still empty or
    /// hold low-resolution previews), so that every deferred entry of a
    /// draft resolves to its placeholder.
    pub(crate) fn final_slots(&self) -> &Slots {
        if self.is_draft() { &[] } else { &self.slots }
    }

    /// The images in the slots of the list's `Item::Deferred` entries.
    #[cfg(test)]
    pub(crate) fn slots(&self) -> &Slots {
        &self.slots
    }

    /// Drop the spatial index (walks become linear), to compare against.
    #[cfg(test)]
    pub(crate) fn drop_index(&mut self) {
        Arc::get_mut(&mut self.list).expect("unshared list").runs.clear();
    }

    /// Entries looked at by an encode and by a cost walk of `region`, and
    /// the number of indexed sequences (to verify that the index is used).
    #[cfg(test)]
    pub(crate) fn walk_counts(&self, region: Rect, transform: Affine) -> (u64, u64, usize) {
        let mut scene = Scene::new();
        let mut stats = EncodeStats::default();
        let mut enc = crate::encode::Encoder::new(&mut scene, &mut stats).with_slots(&self.slots);
        enc.encode_list(&self.list, region, transform);
        let encoded = enc.visited;
        let mut w = crate::cost::CostWalker::new(transform.transform_rect_bbox(region)).with_slots(&self.slots);
        w.list(&self.list, region, transform);
        (encoded, w.visited, self.list.runs.len())
    }

    /// Estimate the Vello resources `encode_region(region, transform)` would
    /// need, so callers can split regions that exceed Vello's fixed buffers
    /// (see [`RegionCost::fits_vello`]).
    pub fn region_cost(&self, region: Rect, transform: Affine) -> RegionCost {
        let region = intersect(region, self.page_rect);
        if is_empty(&region) {
            return RegionCost::default();
        }
        let mut w = crate::cost::CostWalker::new(transform.transform_rect_bbox(region))
            .with_slots(&self.slots)
            .with_lod(self.opts.lod);
        w.list(&self.list, region, transform);
        w.finish()
    }
}

/// Counters collected while encoding one region.
#[derive(Debug, Clone, Copy, Default)]
pub struct EncodeStats {
    /// Display items encoded (after culling).
    pub items: usize,
    /// Image pixels passed to the scene.
    pub image_pixels: u64,
    /// Largest single image passed to the scene, in pixels.
    pub max_image_pixels: u64,
    /// Pixels sampled on the CPU for shadings.
    pub cpu_shading_pixels: u64,
    /// Long paths drawn with only the subpaths that reach the region.
    pub culled_subpath_paths: u64,
}

impl PageContent for PageList {
    fn encode_region(&self, scene: &mut Scene, region: Rect, transform: Affine) {
        self.encode_region_stats(scene, region, transform);
    }

    fn fits_single_render(&self, region: Rect, transform: Affine) -> bool {
        self.region_cost(region, transform).fits_vello()
    }

    fn cost_grid(&self, region: Rect, transform: Affine, cols: u32, rows: u32) -> Option<CostGrid> {
        // The grid covers the whole requested region (callers map cells to
        // pixels of their target); content is only walked inside the page.
        let device = transform.transform_rect_bbox(region);
        let mut w = crate::cost::CostWalker::with_grid(device, cols, rows).with_slots(&self.slots).with_lod(self.opts.lod);
        let inside = intersect(region, self.page_rect);
        if !is_empty(&inside) {
            w.list(&self.list, inside, transform);
        }
        let (cols, rows, segments) = w.into_grid()?;
        Some(CostGrid { cols, rows, segments })
    }

    fn mapped_bytes(&self) -> usize {
        self.stats.mapped_image_bytes
    }

    fn preflight(&self, region: Rect, transform: Affine) -> Preflight {
        let cost = self.region_cost(region, transform);
        Preflight { fits: cost.fits_vello(), segments: Some(cost.segments), small: cost.fits_small() }
    }

    fn is_draft(&self) -> bool {
        PageList::is_draft(self)
    }

    fn refine(&self) -> Option<Arc<dyn PageContent>> {
        self.refined().map(|p| p as Arc<dyn PageContent>)
    }

    fn byte_size(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.list.bytes
            + self.images.iter().map(|i| i.byte_size()).sum::<usize>()
    }

    fn item_count(&self) -> usize {
        self.list.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn print_sizes() {
        use std::mem::size_of;
        println!(
            "Entry {} Item {} Shape {} CompactPath {} Brush {} GlyphInstance {} Stroke {} Rect {} Affine {}",
            size_of::<Entry>(),
            size_of::<Item>(),
            size_of::<Shape>(),
            size_of::<CompactPath>(),
            size_of::<Brush>(),
            size_of::<GlyphInstance>(),
            size_of::<Stroke>(),
            size_of::<Rect>(),
            size_of::<Affine>()
        );
    }

    #[test]
    fn entries_stay_compact() {
        // Display lists of dense pages hold hundreds of thousands of entries.
        assert!(std::mem::size_of::<Entry>() <= 160, "{}", std::mem::size_of::<Entry>());
        assert!(std::mem::size_of::<Brush>() <= 24);
    }
}
