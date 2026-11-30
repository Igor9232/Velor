//! `hayro_interpret::Device` implementation that records a display list.
//!
//! Semantics mirror hayro's CPU renderer (`hayro-0.9.0/src/*.rs`); see the
//! comments on each callback for the corresponding hayro code.

use std::sync::Arc;

use hayro_interpret::encode::EncodedShadingType;
use hayro_interpret::font::{Glyph, GlyphRun, OutlineGlyph};
use hayro_interpret::gradient::SvgGradientKind;
use hayro_interpret::hayro_syntax::object::{Dict, MaybeRef, Object, ObjectIdentifier, Stream};
use hayro_interpret::pattern::{Pattern, TilingPattern};
use hayro_interpret::{
    AnnotationInfo, BlendMode, CacheKey, ClipPath, DeferredImage, Device, DrawMode, DrawProps, FillRule, Image,
    ImageData, ImageDrawProps, LumaData, MaskType, Paint, PaintParams, RasterImage, RenderingIntent, SoftMask, StrokeProps,
};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use parking_lot::RwLock;
use pdfrust_core::kurbo::{self, Affine, BezPath, Rect};
use pdfrust_core::peniko::color::{AlphaColor, DynamicColor, Srgb};
use pdfrust_core::peniko::{self, Color, ColorStop, Extend, Fill, Gradient};

use crate::image::ImageRes;
use crate::layers::RecordOptions;
use crate::pixels::PixelBuf;
use crate::registry::ImageRegistry;
use crate::path::{CompactPath, Mark, PathArena};
use crate::list::{
    Brush, DisplayList, EMPTY, GradientBrush, Entry, GlyphInstance, Item, Mask, MaskKind, Outline, Shape, TilingCell,
    image_bbox, intersect, is_empty, path_bounds, union,
};

/// Which annotations a printed page shows ([`PrintOptions`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnnotationFilter {
    /// The page and every annotation with the `Print` flag.
    #[default]
    All,
    /// The page and its form fields (`Widget` annotations), no comments
    /// or other markup.
    DocumentAndForms,
    /// The page alone.
    NoAnnotations,
    /// Only the form fields, without the page (for pre-printed forms).
    FormFieldsOnly,
}

/// How [`crate::Document::for_print_with`] records and encodes pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrintOptions {
    pub annotations: AnnotationFilter,
    /// Encode with the screen's level of detail (sub-pixel glyphs and
    /// shapes as coverage boxes, see `lod.rs`). Off for print quality.
    pub simplify: bool,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self { annotations: AnnotationFilter::All, simplify: false }
    }
}

/// The annotation being recorded (between `begin_annotation` and
/// `end_annotation`).
struct AnnotFrame {
    /// The list before it.
    entries: usize,
    paths: Mark,
    stack: usize,
    /// Kept (`RecordOptions::widgets_only` leaves out the others).
    keep: bool,
    /// `NoZoom`: its bracket was opened.
    nozoom: bool,
}

/// Bounds of a soft mask rasterized for its transfer function, in pixels,
/// and its largest resolution (pixels per list-space unit).
const MAX_LUT_MASK_EDGE: f64 = 2048.0;
const MAX_LUT_MASK_SCALE: f64 = 4.0;

/// Emit a warning once per process for a given kind of unsupported feature.
macro_rules! warn_once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !ONCE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            log::warn!($($arg)*);
        }
    }};
}
pub(crate) use warn_once;

/// `PDFRUST_PROFILE=1` prints per-image decode timings to stderr.
pub(crate) fn profile_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PDFRUST_PROFILE").is_some())
}

type OutlineEntry = Option<Arc<Outline>>;
/// A decoded image and the extra scale to apply to its transform.
pub(crate) type DecodedImage = (Arc<ImageRes>, (f64, f64));
/// Decoded images of one page, keyed by hayro's image cache key plus the
/// stencil colour (`[0; 4]` for raster images). `None` = failed to decode.
pub(crate) type ImageMap = FxHashMap<(u128, [u8; 4]), Option<DecodedImage>>;

/// Images of up to this many pixels in total are decoded while a page is
/// being interpreted; anything beyond is deferred (see [`Deferral`]). Decoding
/// runs at very roughly 100 Mpx/s, so this keeps the draft of a page within a
/// few tens of milliseconds.
pub(crate) const INLINE_IMAGE_BUDGET: u64 = 6_000_000;

/// Fill of the placeholder drawn where a deferred image will appear.
const PLACEHOLDER: [u8; 4] = [226, 226, 228, 255];

/// An image a draft left out (slot `i` of the page is `images[i]`).
#[derive(Clone)]
pub(crate) struct DeferredSlot {
    /// hayro's image cache key.
    pub(crate) key: u128,
    pub(crate) pixels: u64,
    /// To decode it without interpreting the page again; `None` for an
    /// inline image (the page is then recorded again to complete it).
    pub(crate) handle: Option<DeferredImage>,
}

/// Bookkeeping for a draft interpretation: which large images were left out.
pub(crate) struct Deferral {
    /// Pixels that may still be decoded inline.
    budget: u64,
    /// Slot of each deferred image.
    seen: FxHashMap<u128, u32>,
    /// Every deferred image, in drawing order.
    pub(crate) images: Vec<DeferredSlot>,
    /// Placeholders that were not recorded (empty or non-finite bounding
    /// box): the complete page then differs in more than the slots.
    pub(crate) dropped: usize,
}

impl Deferral {
    pub(crate) fn new(budget: u64) -> Self {
        Self { budget, seen: FxHashMap::default(), images: Vec::new(), dropped: 0 }
    }

    /// Whether the image `key` was left out already.
    fn is_deferred(&self, key: u128) -> bool {
        self.seen.contains_key(&key)
    }

    /// The slot of the image `key` of `px` pixels if it must be left for
    /// later (`handle` is only called for a new slot).
    fn defer(&mut self, key: u128, px: u64, handle: impl FnOnce() -> Option<DeferredImage>) -> Option<u32> {
        if let Some(&slot) = self.seen.get(&key) {
            return Some(slot);
        }
        if px > self.budget {
            let slot = self.images.len() as u32;
            self.seen.insert(key, slot);
            self.images.push(DeferredSlot { key, pixels: px, handle: handle() });
            return Some(slot);
        }
        self.budget -= px;
        None
    }
}

/// What a draft recording left out.
#[derive(Default)]
pub(crate) struct Deferred {
    pub(crate) images: Vec<DeferredSlot>,
    pub(crate) dropped: usize,
}

/// An overprinting paint whose red, green and blue are all below this (of
/// 255) is drawn as it is (`Recorder::paint_blend`): 100 % black through a
/// press profile is about 30.
const OVERPRINT_BLACK: u8 = 48;

/// Document-wide state shared by all `load_page` calls (thread-safe).
#[derive(Default)]
pub(crate) struct Shared {
    /// Glyph outlines keyed by hayro's glyph identifier (font + glyph).
    /// The key hashes the font program's content, so the outlines are
    /// shared with the edited versions of the document as they are.
    outlines: Arc<RwLock<FxHashMap<u128, OutlineEntry>>>,
    /// Decoded images, shared by all pages that use them.
    pub(crate) images: ImageRegistry,
    /// For an edited version of a document (`Document::with_overlay`): the
    /// original document's state, and the objects the edit replaces or adds.
    /// Image keys are object numbers, which the edit may give other content,
    /// so an image that refers to any of those objects is decoded into this
    /// document's own registry; every other image is the original's and
    /// shared with it (see [`Shared::registry_for`]).
    base: Option<(Arc<Shared>, Arc<FxHashSet<ObjectIdentifier>>)>,
    /// The pages simulate overprint (`crate::OverprintPreview`).
    pub(crate) overprint: bool,
}

/// Dictionary entries looked at, at most, to find out whether an image
/// refers to an edited object (beyond that it counts as edited).
const MAX_DEPENDENCY_ENTRIES: usize = 512;

impl Shared {
    /// The state of a document whose pages simulate overprint or not.
    pub(crate) fn new(overprint: bool) -> Self {
        Self { overprint, ..Self::default() }
    }

    /// The state of an edited version of the document `of` belongs to, in
    /// which the objects `changed` were replaced or added.
    pub(crate) fn overlay(of: &Arc<Shared>, changed: impl IntoIterator<Item = ObjectIdentifier>) -> Self {
        let (root, mut all) = match &of.base {
            // An edit of an edit: relative to the original (conservatively
            // with the objects of both edits).
            Some((root, prev)) => (root.clone(), (**prev).clone()),
            None => (of.clone(), FxHashSet::default()),
        };
        all.extend(changed);
        Self {
            outlines: of.outlines.clone(),
            images: ImageRegistry::default(),
            base: Some((root, Arc::new(all))),
            overprint: of.overprint,
        }
    }

    /// The registry the image (or stencil mask) stored in `stream` is
    /// decoded through.
    pub(crate) fn registry_for(&self, stream: &Stream<'_>) -> &ImageRegistry {
        match &self.base {
            Some((root, changed)) if !refers_to(stream.dict(), changed) => &root.images,
            _ => &self.images,
        }
    }

    /// Decodes run through the registries this document uses.
    pub(crate) fn decodes(&self) -> u64 {
        self.images.decodes() + self.base.as_ref().map_or(0, |(root, _)| root.images.decodes())
    }

    fn outline(&self, key: u128, glyph: &OutlineGlyph) -> OutlineEntry {
        if let Some(e) = self.outlines.read().get(&key) {
            return e.clone();
        }
        let path = glyph.outline();
        let entry = if path.elements().is_empty() { None } else { Some(Arc::new(Outline::new(path))) };
        self.outlines.write().insert(key, entry.clone());
        entry
    }
}

/// Whether `dict` is, or refers (directly or through the objects it
/// refers to) to, one of `changed`.
fn refers_to(dict: &Dict<'_>, changed: &FxHashSet<ObjectIdentifier>) -> bool {
    if changed.is_empty() {
        return false;
    }
    if dict.obj_id().is_some_and(|id| changed.contains(&id)) {
        return true;
    }
    let mut budget = MAX_DEPENDENCY_ENTRIES;
    dict_refers_to(dict, changed, 0, &mut budget)
}

fn dict_refers_to(d: &Dict<'_>, changed: &FxHashSet<ObjectIdentifier>, depth: u32, budget: &mut usize) -> bool {
    let keys: Vec<_> = d.keys().collect();
    for key in keys {
        if *budget == 0 {
            return true;
        }
        *budget -= 1;
        if let Some(r) = d.get_ref(key.as_ref()) {
            if changed.contains(&r.into()) {
                return true;
            }
        }
        if depth < 4 {
            if let Some(o) = d.get::<Object<'_>>(key.as_ref()) {
                if object_refers_to(&o, changed, depth + 1, budget) {
                    return true;
                }
            }
        }
    }
    false
}

fn object_refers_to(o: &Object<'_>, changed: &FxHashSet<ObjectIdentifier>, depth: u32, budget: &mut usize) -> bool {
    match o {
        Object::Dict(d) => dict_refers_to(d, changed, depth, budget),
        Object::Stream(s) => dict_refers_to(s.dict(), changed, depth, budget),
        Object::Array(a) => {
            for item in a.raw_iter() {
                if *budget == 0 {
                    return true;
                }
                *budget -= 1;
                if let MaybeRef::Ref(r) = item {
                    if changed.contains(&r.into()) {
                        return true;
                    }
                }
            }
            if depth >= 4 {
                return false;
            }
            a.iter::<Object<'_>>().any(|o| object_refers_to(&o, changed, depth + 1, budget))
        }
        _ => false,
    }
}

/// What a soft mask's transfer function does, as far as it matters here.
#[derive(Debug, PartialEq)]
enum Transfer {
    Identity,
    Constant(u8),
    Invert,
    Other,
}

fn classify_transfer(lut: &[u8; 256]) -> Transfer {
    let close = |f: &dyn Fn(usize) -> u8| lut.iter().enumerate().all(|(i, &v)| v.abs_diff(f(i)) <= 1);
    if close(&|i| i as u8) {
        Transfer::Identity
    } else if close(&|i| 255 - i as u8) {
        Transfer::Invert
    } else if lut.iter().all(|&v| v.abs_diff(lut[0]) <= 1) {
        Transfer::Constant(lut[128])
    } else {
        Transfer::Other
    }
}

struct Frame {
    index: usize,
    bbox: Rect,
    /// Clip bounds for clip frames.
    clip: Option<Rect>,
    /// The path arena before the bracket (and its clip path) was recorded.
    paths: Mark,
}

pub(crate) struct Recorder<'s> {
    shared: &'s Shared,
    entries: Vec<Entry>,
    stack: Vec<Frame>,
    inside_pattern: bool,
    in_type3_glyph: bool,
    masks: FxHashMap<u128, Option<Arc<Mask>>>,
    tilings: FxHashMap<(u128, bool), Arc<TilingCell>>,
    images: ImageMap,
    /// `Some` while recording a draft: large images are left out.
    deferral: Option<Deferral>,
    /// First-level cache of [`Shared::outline`]: no lock per glyph.
    outlines: FxHashMap<u128, OutlineEntry>,
    /// Verbs and points of the paths of `entries`.
    paths: PathArena,
    /// The path last stored by `draw_path` (address of the caller's
    /// elements, handle): hayro paints `B` (fill and stroke) as a fill and
    /// a stroke of the same path, which then share one copy.
    last_path: Option<(usize, CompactPath)>,
    /// The distinct stroke styles of `entries`, and where each one is
    /// (by a hash of its fields).
    strokes: Vec<kurbo::Stroke>,
    stroke_index: FxHashMap<u64, u32>,
    /// For every open transparency group: whether it was left out (drawn
    /// as its content, see `push_transparency_group_with`).
    flattened: Vec<bool>,
    /// Default user space to list space of the page (annotation anchors).
    page_transform: Affine,
    record: RecordOptions,
    annot: Option<AnnotFrame>,
    /// The `NoZoom` annotation brackets of `entries` (see
    /// `DisplayList::nozoom`).
    nozoom: Vec<(usize, kurbo::Point)>,
}

impl<'s> Recorder<'s> {
    pub(crate) fn new(shared: &'s Shared, inside_pattern: bool) -> Self {
        Self {
            shared,
            entries: Vec::new(),
            stack: Vec::new(),
            inside_pattern,
            in_type3_glyph: false,
            masks: FxHashMap::default(),
            tilings: FxHashMap::default(),
            images: FxHashMap::default(),
            deferral: None,
            outlines: FxHashMap::default(),
            paths: PathArena::default(),
            last_path: None,
            strokes: Vec::new(),
            stroke_index: FxHashMap::default(),
            flattened: Vec::new(),
            page_transform: Affine::IDENTITY,
            record: RecordOptions::default(),
            annot: None,
            nozoom: Vec::new(),
        }
    }

    /// Record a page whose initial transform is `t`, as `record` says.
    pub(crate) fn with_page(mut self, t: Affine, record: RecordOptions) -> Self {
        self.page_transform = t;
        self.record = record;
        self
    }

    /// Room for `entries` more entries and paths of `verbs` verbs and `pts`
    /// points, so that the arrays need not grow (and be copied) as often.
    pub(crate) fn reserve(&mut self, entries: usize, verbs: usize, pts: usize) {
        self.entries.reserve(entries);
        self.paths.reserve(verbs, pts);
    }

    /// The index of `stroke` in the list's stroke styles (stored once).
    fn stroke_style(&mut self, stroke: kurbo::Stroke) -> u32 {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        stroke.width.to_bits().hash(&mut h);
        stroke.miter_limit.to_bits().hash(&mut h);
        stroke.dash_offset.to_bits().hash(&mut h);
        (stroke.join as u8, stroke.start_cap as u8, stroke.end_cap as u8).hash(&mut h);
        for d in stroke.dash_pattern.iter() {
            d.to_bits().hash(&mut h);
        }
        let key = h.finish();
        if let Some(&i) = self.stroke_index.get(&key) {
            if self.strokes[i as usize] == stroke {
                return i;
            }
            // A hash collision: store this one too, without an index entry.
            self.strokes.push(stroke);
            return (self.strokes.len() - 1) as u32;
        }
        let i = self.strokes.len() as u32;
        self.strokes.push(stroke);
        self.stroke_index.insert(key, i);
        i
    }

    /// The outline of `glyph` (cached per recorder, then per document).
    fn outline(&mut self, glyph: &OutlineGlyph) -> OutlineEntry {
        let key = glyph.identifier().cache_key();
        if let Some(e) = self.outlines.get(&key) {
            return e.clone();
        }
        let e = self.shared.outline(key, glyph);
        self.outlines.insert(key, e.clone());
        e
    }

    /// Start from images that are already decoded (a draft's inline images
    /// and the ones decoded in parallel by [`DecodeDevice`]).
    pub(crate) fn with_images(mut self, images: ImageMap) -> Self {
        self.images = images;
        self
    }

    /// Record a draft: decode at most `budget` image pixels, defer the rest.
    pub(crate) fn deferring(mut self, budget: u64) -> Self {
        self.deferral = Some(Deferral::new(budget));
        self
    }

    fn sub(&self, inside_pattern: bool) -> Recorder<'s> {
        let mut r = Recorder::new(self.shared, inside_pattern);
        r.in_type3_glyph = self.in_type3_glyph;
        r
    }

    pub(crate) fn finish(self) -> DisplayList {
        self.finish_parts().0
    }

    /// The list, the images decoded for it and what was deferred (empty
    /// unless recording a draft).
    pub(crate) fn finish_parts(mut self) -> (DisplayList, ImageMap, Deferred) {
        // Close anything left open by an unbalanced content stream.
        while !self.stack.is_empty() {
            self.pop();
        }
        let mut entries = self.entries;
        let t0 = std::time::Instant::now();
        let cap = entries.capacity();
        entries.shrink_to_fit();
        self.paths.shrink_to_fit();
        let t1 = std::time::Instant::now();
        let deferred = self.deferral.map(|d| Deferred { images: d.images, dropped: d.dropped }).unwrap_or_default();
        self.strokes.shrink_to_fit();
        let mut list = DisplayList::new(entries, self.paths, self.strokes);
        list.nozoom = std::mem::take(&mut self.nozoom);
        if profile_enabled() && list.entries.len() > 10_000 {
            eprintln!(
                "[profile] list of {} entries (capacity {cap}): shrink {:.2} ms, index {:.2} ms",
                list.entries.len(),
                (t1 - t0).as_secs_f64() * 1e3,
                t1.elapsed().as_secs_f64() * 1e3
            );
        }
        (list, self.images, deferred)
    }

    // ---- list building -------------------------------------------------

    fn leaf(&mut self, bbox: Rect, item: Item) {
        if !leaf_box_ok(&bbox) {
            return;
        }
        if let Some(top) = self.stack.last_mut() {
            top.bbox = union(top.bbox, bbox);
        }
        self.entries.push(Entry { bbox, item });
    }

    /// Open a bracket. `paths`: the arena before its clip path was stored.
    fn push(&mut self, item: Item, clip: Option<Rect>, paths: Mark) {
        let index = self.entries.len();
        self.entries.push(Entry { bbox: EMPTY, item });
        self.stack.push(Frame { index, bbox: EMPTY, clip, paths });
    }

    fn pop(&mut self) {
        let Some(frame) = self.stack.pop() else { return };
        let mut bbox = frame.bbox;
        if let Some(c) = frame.clip {
            bbox = intersect(bbox, c);
        }
        if is_empty(&bbox) || bbox.width() <= 0.0 && bbox.height() <= 0.0 {
            // Nothing visible inside: drop the whole subtree (and its paths).
            self.entries.truncate(frame.index);
            self.paths.truncate(frame.paths);
            self.nozoom.retain(|n| n.0 < frame.index);
            return;
        }
        let end = self.entries.len();
        let e = &mut self.entries[frame.index];
        e.bbox = bbox;
        match &mut e.item {
            Item::PushClip { end: x, .. } | Item::PushGroup { end: x, .. } => *x = end,
            _ => unreachable!(),
        }
        self.entries.push(Entry { bbox, item: Item::Pop });
        if let Some(top) = self.stack.last_mut() {
            top.bbox = union(top.bbox, bbox);
        }
    }

    fn push_group(&mut self, opacity: f32, mask: Option<Arc<Mask>>, blend: BlendMode) {
        let mark = self.paths.mark();
        self.push(Item::PushGroup { opacity, blend, mask, end: 0 }, None, mark);
    }

    /// Run `f` inside a group when a soft mask or non-normal blend mode applies
    /// to a single drawing operation (hayro sets these on the render context).
    fn wrapped(&mut self, soft_mask: Option<&SoftMask<'_>>, blend: BlendMode, f: impl FnOnce(&mut Self)) {
        let mask = soft_mask.and_then(|m| self.mask(m));
        if soft_mask.is_some() && mask.is_none() {
            // A mask that failed to record masks everything out.
            return;
        }
        let wrap = mask.is_some() || blend != BlendMode::Normal;
        if wrap {
            self.push_group(1.0, mask, blend);
        }
        f(self);
        if wrap {
            self.pop();
        }
    }

    // ---- resources -----------------------------------------------------

    fn mask(&mut self, m: &SoftMask<'_>) -> Option<Arc<Mask>> {
        let key = m.cache_key();
        if let Some(e) = self.masks.get(&key) {
            return e.clone();
        }
        let mut kind = match m.mask_type() {
            MaskType::Luminosity => MaskKind::Luminosity,
            MaskType::Alpha => MaskKind::Alpha,
        };
        let bg = m.background_color().to_rgba().to_rgba8();
        let mut background = (kind == MaskKind::Luminosity && bg[..3] != [0, 0, 0])
            .then(|| Color::from_rgba8(bg[0], bg[1], bg[2], 255));
        // The transfer function (`/TR`): the shapes Vello's mask layers can
        // express are applied, others ignored.
        let mut invert = false;
        let lut = m.transfer_lut();
        let list = match lut.as_ref().map(classify_transfer) {
            None | Some(Transfer::Identity) => self.mask_list(m),
            // A constant: a uniform mask of that value (as a luminosity mask
            // over a gray backdrop with nothing drawn on it).
            Some(Transfer::Constant(v)) => {
                kind = MaskKind::Luminosity;
                background = (v != 0).then(|| Color::from_rgba8(v, v, v, 255));
                DisplayList::new(Vec::new(), PathArena::default(), Vec::new())
            }
            Some(Transfer::Invert) if kind == MaskKind::Luminosity => {
                invert = true;
                self.mask_list(m)
            }
            // Any other curve: the mask's values rasterized and mapped.
            Some(_) => {
                let (list, outside) = self.lut_mask(m, lut.as_ref().unwrap(), kind, bg);
                kind = MaskKind::Luminosity;
                background = outside;
                list
            }
        };
        let mask = Some(Arc::new(Mask { kind, list, background, invert }));
        self.masks.insert(key, mask.clone());
        mask
    }

    /// A soft mask whose transfer function `lut` is none of the shapes
    /// Vello's mask layers can express: its values (luminosity over the
    /// backdrop `bg`, or alpha) are rasterized on the CPU over the mask's
    /// bounding box (up to [`MAX_LUT_MASK_EDGE`] pixels), mapped through
    /// `lut` and drawn as a grey image of a luminosity mask whose backdrop
    /// is the mapped value of nothing drawn.
    fn lut_mask(&self, m: &SoftMask<'_>, lut: &[u8; 256], kind: MaskKind, bg: [u8; 4]) -> (DisplayList, Option<Color>) {
        let list = self.mask_list(m);
        let lum = |r: u32, g: u32, b: u32| ((r * 77 + g * 151 + b * 28 + 128) >> 8).min(255) as usize;
        let empty_value = match kind {
            MaskKind::Luminosity => lum(bg[0] as u32, bg[1] as u32, bg[2] as u32),
            MaskKind::Alpha => 0,
        };
        let outside = lut[empty_value];
        let background = (outside != 0).then(|| Color::from_rgba8(outside, outside, outside, 255));
        let empty = || DisplayList::new(Vec::new(), PathArena::default(), Vec::new());
        let b = list.bbox;
        if !leaf_box_ok(&b) || b.width() <= 0.0 || b.height() <= 0.0 {
            return (empty(), background);
        }
        let scale = (MAX_LUT_MASK_EDGE / b.width().max(b.height())).min(MAX_LUT_MASK_SCALE);
        let w = (b.width() * scale).ceil().clamp(1.0, MAX_LUT_MASK_EDGE) as u16;
        let h = (b.height() * scale).ceil().clamp(1.0, MAX_LUT_MASK_EDGE) as u16;
        let t = Affine::scale_non_uniform(w as f64 / b.width(), h as f64 / b.height()) * Affine::translate((-b.x0, -b.y0));
        let px = crate::cpu::rasterize(&list, w, h, &[t]);
        let mut grey = Vec::with_capacity(px.len());
        for p in px.chunks_exact(4) {
            let v = match kind {
                MaskKind::Luminosity => {
                    // Premultiplied content over the opaque backdrop.
                    let inv = 255 - p[3] as u32;
                    let over = |k: usize| p[k] as u32 + (bg[k] as u32 * inv + 127) / 255;
                    lum(over(0), over(1), over(2))
                }
                MaskKind::Alpha => p[3] as usize,
            };
            let o = lut[v];
            grey.extend_from_slice(&[o, o, o, 255]);
        }
        let image = Arc::new(ImageRes::new(w as u32, h as u32, grey, true));
        let transform = t.inverse();
        let bbox = image_bbox(&image, &transform);
        let entries = vec![Entry { bbox, item: Item::Image { image, transform } }];
        (DisplayList::new(entries, PathArena::default(), Vec::new()), background)
    }

    fn mask_list(&self, m: &SoftMask<'_>) -> DisplayList {
        let mut sub = self.sub(self.inside_pattern);
        m.interpret(&mut sub);
        sub.finish()
    }

    fn tiling(&mut self, t: &TilingPattern<'_>, is_stroke: bool) -> Arc<TilingCell> {
        let key = (t.cache_key(), is_stroke);
        if let Some(c) = self.tilings.get(&key) {
            return c.clone();
        }
        let mut sub = self.sub(true);
        t.interpret(&mut sub, Affine::IDENTITY, is_stroke);
        let cell = Arc::new(TilingCell {
            list: sub.finish(),
            bbox: t.bbox,
            x_step: t.x_step as f64,
            y_step: t.y_step as f64,
            matrix: t.matrix,
            opacity: t.opacity,
            rasters: Default::default(),
        });
        self.tilings.insert(key, cell.clone());
        cell
    }

    /// Convert a hayro paint (cf. `hayro/src/paint.rs`). `bbox` is the list-space
    /// bounding box of the painted shape; `intent` is the rendering intent
    /// of the paint (`ri`, `/RI`) for a solid colour (shadings convert
    /// their colours inside hayro's encoder).
    fn brush(&mut self, paint: &Paint<'_>, intent: Option<RenderingIntent>, bbox: Rect, is_stroke: bool) -> Brush {
        match paint {
            Paint::Color(c) => Brush::Solid(color(solid_rgba8(c, intent))),
            Paint::Pattern(p) => match &**p {
                Pattern::Shading(s) => {
                    const NATIVE_GRADIENT_TOLERANCE: f32 = 0.01;
                    let clip = s.shading.clip_path.clone().map(Arc::new);
                    // The shading's colours with the paint's intent (when
                    // one was named).
                    let s = &s.clone().with_rendering_intent(intent);
                    let encoded = s.encode();
                    let native = match &encoded.shading_type {
                        EncodedShadingType::RadialAxial(gradient) => {
                            gradient.as_svg_gradient(&encoded, bbox, NATIVE_GRADIENT_TOLERANCE)
                        }
                        _ => None,
                    };
                    if let Some(native) = native {
                        let stops: Vec<ColorStop> = native
                            .stops
                            .iter()
                            .map(|stop| ColorStop {
                                offset: stop.offset,
                                color: DynamicColor::from_alpha_color(AlphaColor::<Srgb>::new(stop.color)),
                            })
                            .collect();
                        let g = match native.kind {
                            SvgGradientKind::Linear { start, end } => Gradient::new_linear(start, end),
                            SvgGradientKind::Radial { start_center, start_radius, end_center, end_radius } => {
                                Gradient::new_two_point_radial(start_center, start_radius, end_center, end_radius)
                            }
                        }
                        .with_extend(Extend::Pad)
                        .with_stops(stops.as_slice());
                        Brush::Gradient(Box::new(GradientBrush { gradient: g, transform: native.transform, clip }))
                    } else {
                        Brush::Shading { pattern: Arc::new(s.clone()), clip }
                    }
                }
                Pattern::Tiling(t) => Brush::Tiling(self.tiling(t, is_stroke)),
            },
        }
    }

    // ---- drawing -------------------------------------------------------

    /// The blend mode `props` paints with: its own, or Multiply for a paint
    /// that overprints in a document whose pages simulate overprint (see
    /// `crate::OverprintPreview` for what that is and is not).
    ///
    /// A paint that is all but black is left alone: black text set to
    /// overprint is what layout programs write by default, a page has
    /// thousands of them, and black over anything is black either way.
    fn paint_blend(&self, props: &DrawProps<'_>) -> BlendMode {
        if !self.shared.overprint || props.blend_mode != BlendMode::Normal {
            return props.blend_mode;
        }
        match &props.paint {
            Paint::Color(c) if crate::prepress::inspect::overprint_effective(c) => {
                let [r, g, b, _] = c.to_rgba().to_rgba8();
                if r.max(g).max(b) < OVERPRINT_BLACK { BlendMode::Normal } else { BlendMode::Multiply }
            }
            _ => props.blend_mode,
        }
    }

    fn fill(&mut self, shape: Shape, props: &DrawProps<'_>, rule: FillRule) {
        let bbox = props.transform.transform_rect_bbox(shape.bounds(&self.paths));
        if bbox.width() <= 0.0 || bbox.height() <= 0.0 {
            return;
        }
        let brush = self.brush(&props.paint, named_intent(&props.params), bbox, false);
        let item = Item::Fill { shape, transform: props.transform, rule: fill_rule(rule), brush };
        self.wrapped(props.soft_mask.as_ref(), self.paint_blend(props), |s| s.leaf(bbox, item));
    }

    /// cf. `hayro/src/path.rs` (`stroke_path`, `set_stroke_properties`). The
    /// minimum device line width is enforced at encode time, when the scale is known.
    fn stroke(&mut self, shape: Shape, props: &DrawProps<'_>, sp: &StrokeProps, is_text: bool) {
        let stroke = kurbo::Stroke {
            width: sp.line_width as f64,
            join: sp.line_join,
            miter_limit: sp.miter_limit as f64,
            start_cap: sp.line_cap,
            end_cap: sp.line_cap,
            dash_pattern: sp.dash_array.iter().map(|n| *n as f64).collect(),
            dash_offset: sp.dash_offset as f64,
        };
        let extent = stroke.width / 2.0 * stroke.miter_limit.max(std::f64::consts::SQRT_2);
        let local = shape.bounds(&self.paths).inflate(extent, extent);
        let bbox = props.transform.transform_rect_bbox(local);
        if is_empty(&bbox) {
            return;
        }
        // The device width this stroke is widened to *when* it is widened:
        // a line width of 0 always is (ISO 32000-1 8.4.3.2: the thinnest
        // line the device draws), any other width only with "Enhance thin
        // lines" on (`EncodeOptions::enhance_thin_lines`); otherwise it keeps
        // its true width, however thin (`encode::adjust_stroke`). Never
        // inside pattern cells and Type 3 glyphs.
        let min_width = if self.inside_pattern || self.in_type3_glyph {
            0.0
        } else if is_text {
            0.25
        } else {
            1.0
        };
        let brush = self.brush(&props.paint, named_intent(&props.params), bbox, true);
        let style = self.stroke_style(stroke);
        let item = Item::Stroke { shape, transform: props.transform, style, brush, min_width };
        self.wrapped(props.soft_mask.as_ref(), self.paint_blend(props), |s| s.leaf(bbox, item));
    }

    /// `shape` is stored once; a fill and a stroke of it share it.
    fn draw(&mut self, shape: Shape, props: DrawProps<'_>, mode: &DrawMode) {
        match mode {
            DrawMode::Fill(rule) => self.fill(shape, &props, *rule),
            DrawMode::Stroke(sp) => self.stroke(shape, &props, sp, false),
            DrawMode::FillAndStroke(rule, sp) => {
                self.fill(shape, &props, *rule);
                self.stroke(shape, &props, sp, false);
            }
            DrawMode::Invisible => {}
        }
    }

    /// Store `outline` mapped through `t` (glyph space to text space): the
    /// same values as `t * outline.clone()`, without the intermediate path.
    fn push_transformed(&mut self, outline: &Outline, t: Affine) -> CompactPath {
        self.paths.push(outline.path.elements().iter().map(|el| t * *el))
    }

    /// cf. `hayro/src/glyph.rs`.
    fn fill_outline_run(&mut self, run: &GlyphRun<'_, '_>, props: &DrawProps<'_>) {
        let mut glyphs = Vec::with_capacity(run.glyphs().len());
        let mut bbox = EMPTY;
        for g in run.glyphs() {
            let Glyph::Outline(outline) = &**g else { continue };
            let Some(path) = self.outline(outline) else { continue };
            let transform = props.transform * g.transform();
            let gb = transform.transform_rect_bbox(path.bbox);
            if !(gb.x0.is_finite() && gb.y1.is_finite()) || gb.width() <= 0.0 && gb.height() <= 0.0 {
                continue;
            }
            bbox = union(bbox, gb);
            glyphs.push(GlyphInstance { outline: path, transform, bbox: gb });
        }
        if glyphs.is_empty() {
            return;
        }
        let brush = self.brush(&props.paint, named_intent(&props.params), bbox, false);
        let item = Item::Glyphs { glyphs, brush };
        self.wrapped(props.soft_mask.as_ref(), self.paint_blend(props), |s| s.leaf(bbox, item));
    }

    fn stroke_outline_run(&mut self, run: &GlyphRun<'_, '_>, props: &DrawProps<'_>, sp: &StrokeProps) {
        for g in run.glyphs() {
            let Glyph::Outline(outline) = &**g else { continue };
            let Some(path) = self.outline(outline) else { continue };
            let shape = Shape::Path(self.push_transformed(&path, g.transform()));
            self.stroke(shape, props, sp, true);
        }
    }

    // ---- images (cf. `hayro/src/image.rs`) -------------------------------

    /// Stand-in for a deferred image: a neutral fill over its footprint, so
    /// the draft shows where the image will be (and text on top of it stays
    /// readable).
    /// The entry stands for the image of `slot` (see `Item::Deferred`): it
    /// is recorded the way the image would be (same group wrapping), so the
    /// complete page only has to fill the slot.
    fn placeholder(&mut self, w: u32, h: u32, props: &ImageDrawProps<'_>, slot: u32) {
        let rect = Rect::new(0.0, 0.0, w as f64, h as f64);
        let bbox = props.transform.transform_rect_bbox(rect);
        let fill = Item::Fill {
            shape: Shape::Rect(rect),
            transform: props.transform,
            rule: Fill::NonZero,
            brush: Brush::Solid(color(PLACEHOLDER)),
        };
        if !leaf_box_ok(&bbox) {
            if let Some(d) = &mut self.deferral {
                d.dropped += 1;
            }
        }
        let item = Item::Deferred { slot, transform: props.transform, placeholder: Box::new(Entry { bbox, item: fill }) };
        self.wrapped(props.soft_mask.as_ref(), props.blend_mode, |s| s.leaf(bbox, item));
    }

    fn image_leaf(&mut self, image: Arc<ImageRes>, transform: Affine) {
        let bbox = image_bbox(&image, &transform);
        self.leaf(bbox, Item::Image { image, transform });
    }
}

impl<'a> Device<'a> for Recorder<'_> {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        if matches!(draw_mode, DrawMode::Invisible) {
            return;
        }
        let els = path.elements();
        let handle = match self.last_path {
            // Same caller buffer and the same content (checked: the buffer
            // may have been refilled with another path since).
            Some((ptr, h)) if ptr == els.as_ptr() as usize && self.paths.holds(&h, els) => h,
            _ => {
                let h = self.paths.push_bez(path);
                self.last_path = Some((els.as_ptr() as usize, h));
                h
            }
        };
        self.draw(Shape::Path(handle), props, draw_mode);
    }

    fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, draw_mode: &DrawMode) {
        self.draw(Shape::Rect(*rect), props, draw_mode);
    }

    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        let bbox = path_bounds(&clip_path.path);
        let mark = self.paths.mark();
        let shape = Shape::Path(self.paths.push_bez(&clip_path.path));
        self.push(Item::PushClip { shape, rule: fill_rule(clip_path.fill), end: 0 }, Some(bbox), mark);
    }

    fn push_clip_rect(&mut self, rect: &Rect) {
        let r = rect.abs();
        let mark = self.paths.mark();
        self.push(Item::PushClip { shape: Shape::Rect(r), rule: Fill::NonZero, end: 0 }, Some(r), mark);
    }

    fn push_transparency_group(&mut self, opacity: f32, mask: Option<SoftMask<'a>>, blend_mode: BlendMode) {
        let m = mask.as_ref().and_then(|m| self.mask(m));
        if mask.is_some() && m.is_none() {
            // Keep the bracket balanced but make it invisible.
            self.push_group(0.0, None, blend_mode);
            return;
        }
        self.push_group(opacity, m, blend_mode);
        self.flattened.push(false);
    }

    /// A group that is neither isolated nor knockout, without a soft mask,
    /// at full opacity and with the normal blend mode composites exactly as
    /// its content would without it, and its content blends with what is
    /// below it (not with transparency): it is left out, which also lets
    /// non-normal blend modes inside it see the backdrop (Vello's layers are
    /// always isolated). Knockout groups are drawn as ordinary groups
    /// (Vello has no knockout).
    fn push_transparency_group_with(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
        group: &hayro_interpret::GroupAttributes,
    ) {
        if group.knockout {
            warn_once!("knockout transparency groups (/K true) are drawn as ordinary groups");
        }
        if !group.isolated && !group.knockout && mask.is_none() && opacity >= 1.0 && blend_mode == BlendMode::Normal {
            self.flattened.push(true);
            return;
        }
        self.push_transparency_group(opacity, mask, blend_mode);
    }

    fn draw_glyph_run(&mut self, glyph_run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, draw_mode: &DrawMode) {
        let outlines_only = glyph_run.glyphs().iter().all(|g| matches!(&**g, Glyph::Outline(_)));
        if !outlines_only {
            // cf. `draw_glyphs_individually`.
            for g in glyph_run.glyphs() {
                match &**g {
                    Glyph::Outline(o) => {
                        let Some(path) = self.outline(o) else { continue };
                        if matches!(draw_mode, DrawMode::Invisible) {
                            continue;
                        }
                        let shape = Shape::Path(self.push_transformed(&path, g.transform()));
                        match draw_mode {
                            DrawMode::Fill(_) => self.fill(shape, &props, FillRule::NonZero),
                            DrawMode::Stroke(sp) => self.stroke(shape, &props, sp, true),
                            DrawMode::FillAndStroke(_, sp) => {
                                self.fill(shape, &props, FillRule::NonZero);
                                self.stroke(shape, &props, sp, true);
                            }
                            DrawMode::Invisible => {}
                        }
                    }
                    Glyph::Type3(t3) => {
                        if matches!(draw_mode, DrawMode::Invisible) {
                            continue;
                        }
                        let prev = self.in_type3_glyph;
                        self.in_type3_glyph = true;
                        t3.interpret(self, props.transform, g.transform(), &props.paint);
                        self.in_type3_glyph = prev;
                    }
                }
            }
            return;
        }
        match draw_mode {
            DrawMode::Fill(_) => self.fill_outline_run(glyph_run, &props),
            DrawMode::Stroke(sp) => self.stroke_outline_run(glyph_run, &props, sp),
            DrawMode::FillAndStroke(_, sp) => {
                self.fill_outline_run(glyph_run, &props);
                self.stroke_outline_run(glyph_run, &props, sp);
            }
            DrawMode::Invisible => {}
        }
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let key = image.cache_key();
        let transform = props.transform;
        match image {
            Image::Raster(r) => {
                let intent_tag = if props.rendering_intent_explicit
                    || props.rendering_intent != RenderingIntent::default()
                {
                    props.rendering_intent as u8 + 1
                } else {
                    0
                };
                let defer_key = if intent_tag == 0 {
                    key
                } else {
                    key ^ ((intent_tag as u128) << 120)
                };
                let cache_key = (key, [intent_tag, 0, 0, 0]);
                let decoded = match self.images.get(&cache_key) {
                    Some(d) => d.clone(),
                    None => {
                        // An image another loaded page already decoded costs
                        // nothing: a draft uses it rather than a placeholder
                        // (unless this page deferred it already).
                        let registered = r
                            .decode_key()
                            .filter(|_| self.deferral.as_ref().is_none_or(|d| !d.is_deferred(defer_key)))
                            .and_then(|k| self.shared.registry_for(r.stream()).get(&(k, [0; 4])));
                        let decoded = match registered {
                            Some(d) => Some(d),
                            None => {
                                let px = r.width() as u64 * r.height() as u64;
                                let slot = match &mut self.deferral {
                                    Some(d) if !self.in_type3_glyph => d.defer(defer_key, px, || r.deferred()),
                                    _ => None,
                                };
                                if let Some(slot) = slot {
                                    self.placeholder(r.width(), r.height(), &props, slot);
                                    return;
                                }
                                decode_shared(self.shared, &r)
                            }
                        };
                        self.images.insert(cache_key, decoded.clone());
                        decoded
                    }
                };
                let Some((img, (sx, sy))) = decoded else {
                    warn_once!("an image could not be decoded and was not drawn");
                    return;
                };
                let t = transform * Affine::scale_non_uniform(sx, sy);
                self.wrapped(props.soft_mask.as_ref(), props.blend_mode, |s| s.image_leaf(img, t));
            }
            Image::Stencil(st) => {
                if let Paint::Color(c) = st.paint() {
                    // A stencil in a solid colour is an image of that colour,
                    // looked up (per page, then per document) before the mask
                    // is decoded; it keeps the mask's scale factors.
                    let c = solid_rgba8(c, (props.rendering_intent_explicit || props.rendering_intent != RenderingIntent::default()).then_some(props.rendering_intent));
                    let cache_key = (key, c);
                    let decoded = match self.images.get(&cache_key) {
                        Some(d) => d.clone(),
                        None => {
                            let mask = st.mask();
                            let decode = || {
                                let luma = mask.decode(None)?;
                                if luma.width == 0 || luma.height == 0 {
                                    return None;
                                }
                                let sf = (luma.scale_factors.0 as f64, luma.scale_factors.1 as f64);
                                Some((stencil_image(&luma, [c[0], c[1], c[2]], c[3])?, sf))
                            };
                            let decoded = match st.decode_key() {
                                Some(k) => self.shared.registry_for(mask.stream()).get_or_decode((k, c), decode),
                                None => decode(),
                            };
                            self.images.insert(cache_key, decoded.clone());
                            decoded
                        }
                    };
                    let Some((img, (sx, sy))) = decoded else {
                        warn_once!("a stencil mask could not be decoded and was not drawn");
                        return;
                    };
                    let t = transform * Affine::scale_non_uniform(sx, sy);
                    self.wrapped(props.soft_mask.as_ref(), props.blend_mode, |s| s.image_leaf(img, t));
                    return;
                }
                let mut result: Option<(LumaData, Paint<'a>)> = None;
                st.with_stencil(|luma, paint| result = Some((luma, paint.clone())), None);
                let Some((luma, paint)) = result else {
                    warn_once!("a stencil mask could not be decoded and was not drawn");
                    return;
                };
                if luma.width == 0 || luma.height == 0 {
                    return;
                }
                let t = transform
                    * Affine::scale_non_uniform(luma.scale_factors.0 as f64, luma.scale_factors.1 as f64);
                match &paint {
                    // Handled above.
                    Paint::Color(_) => {}
                    Paint::Pattern(_) => {
                        // The stencil becomes an alpha mask over a pattern-filled rect.
                        let Some(white) = stencil_image(&luma, [255, 255, 255], 255) else {
                            warn_once!("a stencil mask is too large to draw");
                            return;
                        };
                        let mut sub = self.sub(self.inside_pattern);
                        sub.image_leaf(white, t);
                        let mask = Arc::new(Mask { kind: MaskKind::Alpha, list: sub.finish(), background: None, invert: false });
                        let rect = Rect::new(0.0, 0.0, luma.width as f64, luma.height as f64);
                        let fill_props = DrawProps {
                            transform: t,
                            paint: paint.clone(),
                            soft_mask: None,
                            blend_mode: BlendMode::Normal,
                            params: PaintParams {
                                rendering_intent: props.rendering_intent,
                                rendering_intent_explicit: props.rendering_intent_explicit,
                                ..Default::default()
                            },
                        };
                        self.wrapped(props.soft_mask.as_ref(), props.blend_mode, |s| {
                            s.push_group(1.0, Some(mask), BlendMode::Normal);
                            s.fill(Shape::Rect(rect), &fill_props, FillRule::NonZero);
                            s.pop();
                        });
                    }
                }
            }
        }
    }

    fn pop_clip(&mut self) {
        self.pop();
    }

    fn pop_transparency_group(&mut self) {
        if self.flattened.pop() != Some(true) {
            self.pop();
        }
    }

    /// Annotations: the ones the recording leaves out (see
    /// `RecordOptions`) are dropped at `end_annotation`; a `NoZoom` one is
    /// recorded inside a bracket listed in `DisplayList::nozoom`, which the
    /// encoder scales by `1 / zoom` about its anchor.
    fn begin_annotation(&mut self, info: &AnnotationInfo) {
        use hayro_interpret::annotation_flags::NO_ZOOM;
        let keep = !self.record.widgets_only || info.subtype == "Widget";
        let nozoom = keep && info.flags & NO_ZOOM != 0 && !self.inside_pattern;
        let mut frame =
            AnnotFrame { entries: self.entries.len(), paths: self.paths.mark(), stack: self.stack.len(), keep, nozoom: false };
        if nozoom {
            let anchor = self.page_transform * info.anchor;
            if anchor.x.is_finite() && anchor.y.is_finite() {
                let mark = self.paths.mark();
                let index = self.entries.len();
                self.push(Item::PushClip { shape: Shape::Rect(Rect::ZERO), rule: Fill::NonZero, end: 0 }, None, mark);
                self.nozoom.push((index, anchor));
                frame.nozoom = true;
            }
        }
        self.annot = Some(frame);
    }

    fn end_annotation(&mut self) {
        let Some(f) = self.annot.take() else { return };
        if !f.keep {
            if self.stack.len() == f.stack {
                self.entries.truncate(f.entries);
                self.paths.truncate(f.paths);
                self.nozoom.retain(|n| n.0 < f.entries);
                self.last_path = None;
            }
            return;
        }
        if !f.nozoom {
            return;
        }
        // Brackets the appearance left open are closed with it.
        while self.stack.len() > f.stack + 1 {
            self.pop();
        }
        if self.stack.len() != f.stack + 1 {
            return;
        }
        let Some(&(_, anchor)) = self.nozoom.last() else { return };
        let top = self.stack.last_mut().unwrap();
        if !is_empty(&top.bbox) {
            // Large enough for the content at any scale up to the largest.
            let grown = Affine::scale_about(crate::encode::MAX_NOZOOM_SCALE, anchor).transform_rect_bbox(top.bbox);
            let grown = union(union(top.bbox, grown), Rect::from_points(anchor, anchor));
            top.bbox = grown;
            // The bracket is a clip to its own box: a no-op for walks that
            // do not know about `NoZoom`.
            if let Item::PushClip { shape, .. } = &mut self.entries[top.index].item {
                *shape = Shape::Rect(grown);
            }
        }
        self.pop();
    }
}

/// A stencil mask painted in `rgb` at `alpha`, as premultiplied RGBA8
/// (`None` if its pixels cannot be allocated, see `PixelBuf::try_zeroed`).
fn stencil_image(stencil: &LumaData, rgb: [u8; 3], alpha: u8) -> Option<Arc<ImageRes>> {
    let (w, h) = (stencil.width, stencil.height);
    let mut rgba = PixelBuf::try_zeroed((w as usize).checked_mul(h as usize)?.checked_mul(4)?)?;
    for (p, &m) in rgba.as_mut_slice().as_chunks_mut::<4>().0.iter_mut().zip(stencil.data.iter()) {
        let a = (m as u32 * alpha as u32 + 127) / 255;
        p[0] = ((rgb[0] as u32 * a + 127) / 255) as u8;
        p[1] = ((rgb[1] as u32 * a + 127) / 255) as u8;
        p[2] = ((rgb[2] as u32 * a + 127) / 255) as u8;
        p[3] = a as u8;
    }
    Some(Arc::new(ImageRes::new(w, h, rgba, stencil.interpolate).with_stencil_rgb(rgb)))
}

/// Decode `r` through the document's image registry when it has a decode
/// key (see `registry.rs`), else directly.
pub(crate) fn decode_shared(shared: &Shared, r: &RasterImage<'_>) -> Option<DecodedImage> {
    match r.decode_key() {
        Some(k) => shared.registry_for(r.stream()).get_or_decode((k, [0; 4]), || decode_raster(r)),
        None => decode_raster(r),
    }
}

/// Whether a leaf with this bounding box is recorded.
#[inline]
pub(crate) fn leaf_box_ok(bbox: &Rect) -> bool {
    !is_empty(bbox) && bbox.x0.is_finite() && bbox.y0.is_finite() && bbox.x1.is_finite() && bbox.y1.is_finite()
}

fn fill_rule(r: FillRule) -> Fill {
    match r {
        FillRule::NonZero => Fill::NonZero,
        FillRule::EvenOdd => Fill::EvenOdd,
    }
}

fn color(c: [u8; 4]) -> Color {
    Color::from_rgba8(c[0], c[1], c[2], c[3])
}

/// The rendering intent a paint names (`ri`, `/RI`; an explicit
/// `/RelativeColorimetric` included), `None` when the graphics state never
/// named one: content without an intent converts with hayro's default
/// transform as before (see `README.pdfrust.md` of hayro-interpret: the
/// default is kept, changing it would change how ordinary print documents
/// with LUT output profiles look, images included).
#[inline]
fn named_intent(p: &PaintParams) -> Option<RenderingIntent> {
    (p.rendering_intent_explicit || p.rendering_intent != RenderingIntent::default()).then_some(p.rendering_intent)
}

/// A solid colour in sRGB with rendering intent `intent`: `None` takes
/// `to_rgba` (hayro's cached default transform, as before); an intent
/// converts through the profile's table for it (where the colour space has
/// an ICC profile; others convert as `to_rgba`).
#[inline]
fn solid_rgba8(c: &hayro_interpret::color::Color, intent: Option<RenderingIntent>) -> [u8; 4] {
    match intent {
        None => c.to_rgba().to_rgba8(),
        Some(i) => c.to_rgba_with_intent(i).to_rgba8(),
    }
}

/// Decode a raster image through hayro (filters, colour conversion, soft
/// mask) into premultiplied RGBA8: through the fused decoder when it covers
/// the image, else through `with_rgba` and [`compose_rgba`] (same bytes).
pub(crate) fn decode_raster(r: &RasterImage<'_>) -> Option<DecodedImage> {
    if !fused_disabled() {
        if let Some(d) = decode_fused(r) {
            return Some(d);
        }
        if profile_enabled() {
            eprintln!("[profile] image {}x{}: not covered by the fused decode", r.width(), r.height());
        }
    }
    decode_raster_composed(r)
}

/// `PDFRUST_NO_FUSED=1` decodes every image through `with_rgba` (to compare).
pub(crate) fn fused_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("PDFRUST_NO_FUSED").is_some())
}

/// hayro's fused decode (`RasterImage::decode_rgba8_premultiplied`) straight
/// into a [`PixelBuf`] (a mapped temporary file for large images): no
/// full-size RGB intermediate and no separate composition pass. `None` when
/// hayro does not cover the image or it fails to decode; the caller then
/// takes the `with_rgba` path, which also decides whether the image can be
/// decoded at all.
pub(crate) fn decode_fused(r: &RasterImage<'_>) -> Option<DecodedImage> {
    let t0 = std::time::Instant::now();
    let mut buf: Option<PixelBuf> = None;
    let slot = &mut buf;
    let info = r.decode_rgba8_premultiplied(None, move |info| {
        if info.width == 0 || info.height == 0 {
            return None;
        }
        // hayro sizes the output as the union of the colour and the mask
        // planes; when the mask is larger in one direction only, that union
        // can be far larger than either plane (a 1 x 65535 image with a
        // 65535 x 1 mask: 17 GB). Such images take the composed path, which
        // sizes the output by the larger plane instead (see `target_size`).
        let (tw, th, cw, ch) = (info.width, info.height, info.color_width, info.color_height);
        if (tw > cw) != (th > ch) && tw as u64 * th as u64 > (cw as u64 * ch as u64).saturating_mul(2) {
            return None;
        }
        // A fresh heap buffer or a sparse file reads as zeros without being
        // written: costs nothing, and hayro need not zero it again.
        Some((slot.insert(PixelBuf::try_zeroed(info.byte_len())?).as_mut_slice(), true))
    })?;
    let rgba = buf?;
    if rgba.len() != info.byte_len() {
        return None;
    }
    let t1 = std::time::Instant::now();
    let res = Arc::new(ImageRes::new(info.width, info.height, rgba, info.interpolate).with_continuous_tone(r.bits_per_component() > 1));
    if profile_enabled() {
        eprintln!(
            "[profile] image {}x{}: fused decode {:.0} ms ({}), mips {:.0} ms",
            info.width,
            info.height,
            (t1 - t0).as_secs_f64() * 1e3,
            if res.mapped_bytes() > 0 { "mapped" } else { "heap" },
            t1.elapsed().as_secs_f64() * 1e3
        );
    }
    Some((res, info.scale()))
}

/// A preview of `r` at 1/8 resolution (hayro's
/// `RasterImage::decode_rgba8_preview`, baseline JPEGs only) on the heap,
/// scaled to cover the `w x h` image (its dictionary size) like the
/// complete decode does.
pub(crate) fn decode_preview(r: &RasterImage<'_>, w: u32, h: u32) -> Option<DecodedImage> {
    let t0 = std::time::Instant::now();
    let mut buf: Option<PixelBuf> = None;
    let slot = &mut buf;
    let info = r.decode_rgba8_preview(move |info| {
        if info.width == 0 || info.height == 0 {
            return None;
        }
        Some((slot.insert(PixelBuf::try_zeroed(info.byte_len())?).as_mut_slice(), true))
    })?;
    let rgba = buf?;
    if rgba.len() != info.byte_len() {
        return None;
    }
    let res = Arc::new(ImageRes::new(info.width, info.height, rgba, info.interpolate).with_continuous_tone(r.bits_per_component() > 1));
    if profile_enabled() {
        eprintln!(
            "[profile] image {w}x{h}: preview {}x{} in {:.0} ms",
            info.width,
            info.height,
            t0.elapsed().as_secs_f64() * 1e3
        );
    }
    Some((res, (w as f64 / info.width as f64, h as f64 / info.height as f64)))
}

/// The decode through `with_rgba` + [`compose_rgba`].
pub(crate) fn decode_raster_composed(r: &RasterImage<'_>) -> Option<DecodedImage> {
    let t0 = std::time::Instant::now();
    let mut decoded = None;
    let mut convert = std::time::Duration::ZERO;
    let continuous_tone = r.bits_per_component() > 1;
    r.with_rgba(
        |data, alpha| {
            let t1 = std::time::Instant::now();
            decoded = to_image(data, alpha, continuous_tone);
            convert = t1.elapsed();
        },
        None,
    );
    if profile_enabled() {
        eprintln!(
            "[profile] image {}x{}: decode {:.0} ms, convert {:.0} ms",
            r.width(),
            r.height(),
            (t0.elapsed() - convert).as_secs_f64() * 1e3,
            convert.as_secs_f64() * 1e3
        );
    }
    decoded
}

fn to_image(data: ImageData, alpha: Option<LumaData>, continuous_tone: bool) -> Option<DecodedImage> {
    let (sx, sy) = data.scale_factors();
    let interpolate = data.interpolate() || alpha.as_ref().is_some_and(|a| a.interpolate);
    let (w, h) = (data.width(), data.height());
    if w == 0 || h == 0 {
        return None;
    }
    let (tw, th) = match &alpha {
        Some(a) => target_size((w, h), (a.width, a.height)),
        None => (w, h),
    };
    let (src, n): (&[u8], usize) = match &data {
        ImageData::Rgb(rgb) => (&rgb.data, 3),
        ImageData::Luma(l) => (&l.data, 1),
    };
    if (w as usize).checked_mul(h as usize).and_then(|p| p.checked_mul(n)).is_none_or(|need| src.len() < need) {
        return None;
    }
    let alpha_src = match &alpha {
        Some(a) if a.width > 0 && a.height > 0 && a.data.len() >= a.width as usize * a.height as usize => {
            Some((&a.data[..], a.width as usize, a.height as usize))
        }
        Some(_) => return None,
        None => None,
    };
    let t0 = std::time::Instant::now();
    let rgba = compose_rgba(src, w as usize, h as usize, n, alpha_src, tw as usize, th as usize)?;
    let t1 = std::time::Instant::now();
    // Free hayro's buffers before the image is kept.
    drop(data);
    drop(alpha);
    let res = Arc::new(ImageRes::new(tw, th, rgba, interpolate).with_continuous_tone(continuous_tone));
    if profile_enabled() {
        eprintln!(
            "[profile] image {tw}x{th}: compose {:.0} ms ({}), mips {:.0} ms",
            (t1 - t0).as_secs_f64() * 1e3,
            if res.mapped_bytes() > 0 { "mapped" } else { "heap" },
            t1.elapsed().as_secs_f64() * 1e3
        );
    }
    // Scale so that the (possibly upsampled) image still covers w x h.
    Some((res, (sx as f64 * w as f64 / tw as f64, sy as f64 * h as f64 / th as f64)))
}

/// The size an image with a colour plane of `c` and a soft mask of `a`
/// pixels is composed at: the union of the two (the larger plane decides
/// each direction, the smaller one is scaled up), unless that union is more
/// than twice as large as the larger plane (the mask is larger in one
/// direction only, e.g. 1 x 65535 and 65535 x 1): then the larger plane's
/// size, and the other plane is resampled to it.
fn target_size(c: (u32, u32), a: (u32, u32)) -> (u32, u32) {
    let union = (c.0.max(a.0), c.1.max(a.1));
    let px = |s: (u32, u32)| s.0 as u64 * s.1 as u64;
    if px(union) <= px(c).max(px(a)).saturating_mul(2) {
        union
    } else if px(a) > px(c) {
        a
    } else {
        c
    }
}

/// Combine colour (`n` channels: 1 = gray, 3 = RGB, `sw x sh`) and an optional
/// alpha plane into premultiplied RGBA8 of `dw x dh`, nearest-neighbour
/// scaling whichever plane differs in size. Rows are processed in parallel:
/// this touches every pixel of images that can have hundreds of megapixels.
/// `None` when the output cannot be allocated (see `PixelBuf::try_zeroed`).
fn compose_rgba(
    src: &[u8],
    sw: usize,
    sh: usize,
    n: usize,
    alpha: Option<(&[u8], usize, usize)>,
    dw: usize,
    dh: usize,
) -> Option<PixelBuf> {
    let mut out = PixelBuf::try_zeroed(dw.checked_mul(dh)?.checked_mul(4)?)?;
    let same = dw == sw && dh == sh;
    let xmap: Vec<usize> = if same { Vec::new() } else { (0..dw).map(|x| (x * sw / dw).min(sw - 1)).collect() };
    let amap: Vec<usize> = match alpha {
        Some((_, aw, ah)) if aw != dw || ah != dh => (0..dw).map(|x| (x * aw / dw).min(aw - 1)).collect(),
        _ => Vec::new(),
    };
    out.as_mut_slice().par_chunks_mut(dw * 4).enumerate().for_each(|(y, row)| {
        let sy = if same { y } else { (y * sh / dh).min(sh - 1) };
        let srow = &src[sy * sw * n..(sy + 1) * sw * n];
        let px = row.as_chunks_mut::<4>().0;
        match (n, same) {
            (3, true) => {
                for (d, s) in px.iter_mut().zip(srow.as_chunks::<3>().0) {
                    *d = [s[0], s[1], s[2], 255];
                }
            }
            (3, false) => {
                for (d, &sx) in px.iter_mut().zip(&xmap) {
                    *d = [srow[sx * 3], srow[sx * 3 + 1], srow[sx * 3 + 2], 255];
                }
            }
            (_, true) => {
                for (d, &g) in px.iter_mut().zip(srow) {
                    *d = [g, g, g, 255];
                }
            }
            (_, false) => {
                for (d, &sx) in px.iter_mut().zip(&xmap) {
                    let g = srow[sx];
                    *d = [g, g, g, 255];
                }
            }
        }
        if let Some((a, aw, ah)) = alpha {
            let ay = (y * ah / dh).min(ah - 1);
            let arow = &a[ay * aw..(ay + 1) * aw];
            // Branchless (multiplying by 255 is exact), so it vectorizes.
            let premultiply = |d: &mut [u8; 4], al: u8| {
                let a = al as u32;
                *d = [mul_div255(d[0], a), mul_div255(d[1], a), mul_div255(d[2], a), al];
            };
            if amap.is_empty() {
                for (d, &al) in px.iter_mut().zip(arow) {
                    premultiply(d, al);
                }
            } else {
                for (d, &ax) in px.iter_mut().zip(&amap) {
                    premultiply(d, arow[ax]);
                }
            }
        }
    });
    Some(out)
}

/// `round(v * a / 255)` for `v, a` in `0..=255`, without a division: the
/// same value as `(v * a + 127) / 255` (proven for all 65536 pairs by a
/// test; 255 is odd, so there are no ties to round).
#[inline(always)]
fn mul_div255(v: u8, a: u32) -> u8 {
    let t = v as u32 * a + 128;
    ((t + (t >> 8)) >> 8) as u8
}

/// A device that draws nothing and only decodes the raster images it is
/// asked for. Running several of these over the same page on different
/// threads decodes a page's large images in parallel (hayro hands images to
/// a device only for the duration of the `draw_image` call, so they cannot
/// be collected and decoded later).
pub(crate) struct DecodeDevice<'w> {
    shared: &'w Shared,
    wanted: &'w FxHashSet<u128>,
    pub(crate) decoded: Vec<(u128, Option<DecodedImage>)>,
}

impl<'w> DecodeDevice<'w> {
    pub(crate) fn new(shared: &'w Shared, wanted: &'w FxHashSet<u128>) -> Self {
        Self { shared, wanted, decoded: Vec::new() }
    }
}

impl<'a> Device<'a> for DecodeDevice<'_> {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_image(&mut self, image: Image<'a, '_>, _: ImageDrawProps<'a>) {
        let key = image.cache_key();
        if let Image::Raster(r) = image {
            if self.wanted.contains(&key) && !self.decoded.iter().any(|(k, _)| *k == key) {
                self.decoded.push((key, decode_shared(self.shared, &r)));
            }
        }
    }
}

#[allow(dead_code)]
fn _assert_types() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<hayro_interpret::pattern::ShadingPattern>();
    send_sync::<peniko::Gradient>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_rgb_opaque() {
        let src = [10u8, 20, 30, 40, 50, 60];
        assert_eq!(compose_rgba(&src, 2, 1, 3, None, 2, 1).unwrap().as_slice(), [10, 20, 30, 255, 40, 50, 60, 255]);
        let gray = [7u8, 9];
        assert_eq!(compose_rgba(&gray, 2, 1, 1, None, 2, 1).unwrap().as_slice(), [7, 7, 7, 255, 9, 9, 9, 255]);
    }

    #[test]
    fn compose_premultiplies_and_scales_planes() {
        // 1x1 colour under a 2x2 alpha plane: colour is stretched, alpha applied.
        let src = [200u8, 100, 0];
        let alpha = [255u8, 128, 0, 255];
        let out = compose_rgba(&src, 1, 1, 3, Some((&alpha, 2, 2)), 2, 2).unwrap();
        let out = out.as_slice();
        assert_eq!(&out[0..4], [200, 100, 0, 255]);
        assert_eq!(&out[4..8], [100, 50, 0, 128]);
        assert_eq!(&out[8..12], [0, 0, 0, 0]);
        assert_eq!(&out[12..16], [200, 100, 0, 255]);
        // 2x2 colour under a 1x1 alpha plane: alpha is stretched.
        let src = [255u8; 12];
        let out = compose_rgba(&src, 2, 2, 3, Some((&[51], 1, 1)), 2, 2).unwrap();
        assert!(out.as_slice().as_chunks::<4>().0.iter().all(|p| *p == [51, 51, 51, 51]));
    }

    /// A soft mask larger than its image in one direction only is not
    /// composed at the union of the two sizes (which can be enormous), but
    /// at the size of the larger plane.
    #[test]
    fn masks_larger_in_one_direction_do_not_blow_up() {
        // Ordinary cases: the union.
        assert_eq!(target_size((100, 50), (100, 50)), (100, 50));
        assert_eq!(target_size((100, 50), (200, 100)), (200, 100));
        assert_eq!(target_size((100, 50), (50, 25)), (100, 50));
        assert_eq!(target_size((100, 100), (150, 100)), (150, 100));
        // 1 x 65535 with 65535 x 1: not 65535 x 65535 (17 GB of RGBA).
        assert_eq!(target_size((1, 65535), (65535, 1)), (1, 65535));
        assert_eq!(target_size((2, 65535), (65535, 3)), (65535, 3));
        // The smaller plane is resampled to it: a 1x3 colour column under a
        // 3x1 alpha row.
        let src = [10u8, 10, 10, 20, 20, 20, 30, 30, 30];
        let (w, h) = target_size((1, 3), (3, 1));
        let out = compose_rgba(&src, 1, 3, 3, Some((&[255, 0, 255], 3, 1)), w as usize, h as usize).unwrap();
        assert_eq!((w, h), (1, 3));
        assert_eq!(out.as_slice(), [10, 10, 10, 255, 20, 20, 20, 255, 30, 30, 30, 255]);
    }

    /// The shift form of the premultiplication is the division form, for
    /// every (value, alpha) pair.
    #[test]
    fn mul_div255_is_exact() {
        for v in 0..=255u32 {
            for a in 0..=255u32 {
                assert_eq!(mul_div255(v as u8, a) as u32, (v * a + 127) / 255, "{v} * {a}");
            }
        }
    }

    /// Premultiplication through `compose_rgba` (both alpha paths) matches
    /// the per-pixel division it replaced, for every (value, alpha) pair.
    #[test]
    fn compose_premultiplies_every_pair_exactly() {
        // 256 x 256 RGB: red = column (value), alpha = row.
        let (w, h) = (256usize, 256usize);
        let mut src = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                src[(y * w + x) * 3..][..3].copy_from_slice(&[x as u8, 255 - x as u8, (x * 7) as u8]);
            }
        }
        let alpha: Vec<u8> = (0..h).flat_map(|y| std::iter::repeat_n(y as u8, w)).collect();
        let want = |x: usize, y: usize| -> [u8; 4] {
            let a = y as u32;
            let d = |v: u8| ((v as u32 * a + 127) / 255) as u8;
            [d(x as u8), d(255 - x as u8), d((x * 7) as u8), y as u8]
        };
        let out = compose_rgba(&src, w, h, 3, Some((&alpha, w, h)), w, h).unwrap();
        for (i, p) in out.as_slice().as_chunks::<4>().0.iter().enumerate() {
            assert_eq!(*p, want(i % w, i / w), "pixel {i}");
        }
        // Colour at twice the resolution of the alpha plane: alpha is
        // stretched (`amap`).
        let mut src2 = vec![0u8; 4 * w * h * 3];
        for y in 0..2 * h {
            for x in 0..2 * w {
                let v = (x / 2) as u8;
                src2[(y * 2 * w + x) * 3..][..3].copy_from_slice(&[v, 255 - v, (x / 2 * 7) as u8]);
            }
        }
        let out = compose_rgba(&src2, 2 * w, 2 * h, 3, Some((&alpha, w, h)), 2 * w, 2 * h).unwrap();
        for (i, p) in out.as_slice().as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i % (2 * w), i / (2 * w));
            assert_eq!(*p, want(x / 2, y / 2), "pixel {x},{y}");
        }
    }

    /// The data of ICC tag `sig`, if the profile has it.
    fn icc_tag<'p>(icc: &'p [u8], sig: &[u8; 4]) -> Option<&'p [u8]> {
        let n = u32::from_be_bytes(icc.get(128..132)?.try_into().ok()?) as usize;
        (0..n.min(256)).find_map(|i| {
            let e = icc.get(132 + i * 12..144 + i * 12)?;
            (&e[..4] == sig).then(|| {
                let off = u32::from_be_bytes(e[4..8].try_into().unwrap()) as usize;
                let len = u32::from_be_bytes(e[8..12].try_into().unwrap()) as usize;
                icc.get(off..off.checked_add(len)?)
            })?
        })
    }

    /// `ri` and `/RI` reach the colour conversion of solid fills: with a
    /// CMYK LUT profile whose perceptual, colorimetric and saturation
    /// tables differ (Windows' RSWOP.icm), the fills differ by intent; the
    /// default intent is RelativeColorimetric with Adobe BPC (ISO 32000-1
    /// §8.6.5.8 & Adobe Acrobat).
    #[test]
    fn rendering_intent_changes_icc_fills() {
        use crate::testpdf::{Builder, V};
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let path = std::path::Path::new(&root).join(r"System32\spool\drivers\color\RSWOP.icm");
        let Ok(icc) = std::fs::read(&path) else {
            eprintln!("skipped: no {}", path.display());
            return;
        };
        let (a2b0, a2b1, a2b2) = (icc_tag(&icc, b"A2B0"), icc_tag(&icc, b"A2B1"), icc_tag(&icc, b"A2B2"));
        if a2b0.is_none() || (a2b0 == a2b1 && a2b0 == a2b2) {
            eprintln!("skipped: the profile's tables do not differ by intent");
            return;
        }
        let colors = ["0.2 0.5 0.1 0", "0.8 0.1 0.6 0.1", "0 0.9 0.9 0", "0.6 0.6 0 0.2", "0.75 0.68 0.67 0.90", "0 0 0 0"];
        let intents = ["", "/Perceptual ri", "/RelativeColorimetric ri", "/Saturation ri", "/AbsoluteColorimetric ri", "/GS0 gs"];
        let mut content = String::from("/CS0 cs\n");
        for c in colors {
            for i in intents {
                content.push_str(&format!("q {i} {c} sc 0 0 10 10 re f Q\n"));
            }
        }
        let mut b = Builder::new();
        b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2))]));
        b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
        b.add(
            3,
            V::dict(&[
                ("Type", V::name("Page")),
                ("Parent", V::Ref(2)),
                ("MediaBox", V::rect([0.0, 0.0, 100.0, 100.0])),
                ("Contents", V::Ref(4)),
                (
                    "Resources",
                    V::dict(&[
                        ("ColorSpace", V::dict(&[("CS0", V::Arr(vec![V::name("ICCBased"), V::Ref(5)]))])),
                        ("ExtGState", V::dict(&[("GS0", V::dict(&[("RI", V::name("Saturation"))]))])),
                    ]),
                ),
            ]),
        );
        b.stream(4, &[], content.as_bytes());
        b.stream(5, &[("N", V::Int(4))], &icc);
        let doc = crate::Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let page = doc.load_page_list(0).unwrap();
        let fills: Vec<[u8; 4]> = page
            .display_list()
            .entries
            .iter()
            .filter_map(|e| match &e.item {
                Item::Fill { brush: Brush::Solid(c), .. } => Some(c.to_rgba8().to_u8_array()),
                _ => None,
            })
            .collect();
        assert_eq!(fills.len(), colors.len() * intents.len(), "{fills:?}");
        let mut differs = (false, false);
        let rows: Vec<&[[u8; 4]]> = fills.chunks(intents.len()).collect();
        for &row in &rows[..4] {
            let [default, perceptual, relative, saturation, absolute, gs] = row.try_into().unwrap();
            // No intent named: ISO 32000-1 default is RelativeColorimetric + BPC.
            assert_eq!(relative, default, "the default matches RelativeColorimetric");
            assert_eq!(gs, saturation, "/RI in an ExtGState is the ri operator");
            differs.0 |= saturation != perceptual;
            differs.1 |= absolute != relative || relative != perceptual;
        }
        // Rich black under RelativeColorimetric + Adobe BPC must map to deep
        // black (not washed-out ~30+ gray), whereas AbsoluteColorimetric omits BPC.
        let [_, _, rel_black, _, abs_black, _] = rows[4].try_into().unwrap();
        assert!(rel_black[0] < 20 && rel_black[1] < 20 && rel_black[2] < 20, "BPC rich black: {rel_black:?}");
        assert!(abs_black[0] > rel_black[0] + 10, "AbsoluteColorimetric skips BPC: {abs_black:?} vs {rel_black:?}");
        // Paper white under AbsoluteColorimetric shifts away from display [255,255,255].
        let [_, _, rel_white, _, abs_white, _] = rows[5].try_into().unwrap();
        assert!(rel_white[0] >= 250 && rel_white[1] >= 250 && rel_white[2] >= 250, "RelCol white: {rel_white:?}");
        assert!(abs_white[0] < 252 || abs_white[1] < 252 || abs_white[2] < 252, "AbsCol paper white: {abs_white:?}");
        if a2b2.is_some() && a2b2 != a2b0 {
            assert!(differs.0, "saturation and perceptual tables differ, so must the fills: {fills:?}");
        }
        if a2b1.is_some() && a2b1 != a2b0 {
            assert!(differs.1, "colorimetric and perceptual tables differ, so must the fills: {fills:?}");
        }
    }

    /// Shadings take the paint's rendering intent too; without a named intent
    /// they default to RelativeColorimetric + BPC.
    #[test]
    fn rendering_intent_reaches_shadings() {
        use crate::testpdf::{Builder, V};
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let path = std::path::Path::new(&root).join(r"System32\spool\drivers\color\RSWOP.icm");
        let Ok(icc) = std::fs::read(&path) else {
            eprintln!("skipped: no {}", path.display());
            return;
        };
        let (a2b0, a2b2) = (icc_tag(&icc, b"A2B0"), icc_tag(&icc, b"A2B2"));
        let intents = ["", "/RelativeColorimetric ri", "/Perceptual ri", "/Saturation ri", "/GS0 gs"];
        let mut content = String::new();
        for i in intents {
            content.push_str(&format!("q {i} /Sh0 sh Q\n"));
        }
        let shading = V::dict(&[
            ("ShadingType", V::Int(2)),
            ("ColorSpace", V::Arr(vec![V::name("ICCBased"), V::Ref(5)])),
            ("Coords", V::Arr(vec![V::Int(0), V::Int(0), V::Int(100), V::Int(0)])),
            (
                "Function",
                V::dict(&[
                    ("FunctionType", V::Int(2)),
                    ("Domain", V::Arr(vec![V::Int(0), V::Int(1)])),
                    ("C0", V::Arr(vec![V::Real(0.2), V::Real(0.5), V::Real(0.1), V::Int(0)])),
                    ("C1", V::Arr(vec![V::Real(0.8), V::Real(0.1), V::Real(0.6), V::Real(0.1)])),
                    ("N", V::Int(1)),
                ]),
            ),
        ]);
        let mut b = Builder::new();
        b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2))]));
        b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
        b.add(
            3,
            V::dict(&[
                ("Type", V::name("Page")),
                ("Parent", V::Ref(2)),
                ("MediaBox", V::rect([0.0, 0.0, 100.0, 100.0])),
                ("Contents", V::Ref(4)),
                (
                    "Resources",
                    V::dict(&[("Shading", V::dict(&[("Sh0", shading)])), ("ExtGState", V::dict(&[("GS0", V::dict(&[("RI", V::name("Saturation"))]))]))]),
                ),
            ]),
        );
        b.stream(4, &[], content.as_bytes());
        b.stream(5, &[("N", V::Int(4))], &icc);
        let doc = crate::Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let page = doc.load_page_list(0).unwrap();
        let shades: Vec<String> = page
            .display_list()
            .entries
            .iter()
            .filter_map(|e| match &e.item {
                Item::Fill { brush: Brush::Gradient(g), .. } => Some(format!("{:?}", g.gradient.stops)),
                Item::Fill { brush: Brush::Shading { pattern, .. }, .. } => Some(format!("{:?}", pattern.encode().sample(pdfrust_core::kurbo::Point::new(0.5, 0.0)))),
                _ => None,
            })
            .collect();
        assert_eq!(shades.len(), intents.len(), "{shades:?}");
        let [default, relative, perceptual, saturation, gs] = shades.try_into().unwrap();
        assert_eq!(default, relative, "default shading uses RelativeColorimetric + BPC");
        assert_eq!(gs, saturation, "/RI is the ri operator");
        if a2b2.is_some() && a2b2 != a2b0 {
            assert_ne!(saturation, perceptual, "the saturation table differs, so must the shading");
        }
    }

    /// Raster images honour the graphics-state `ri` operator and image `/Intent`.
    #[test]
    fn rendering_intent_reaches_raster_images() {
        use crate::testpdf::{Builder, V};
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let path = std::path::Path::new(&root).join(r"System32\spool\drivers\color\RSWOP.icm");
        let Ok(icc) = std::fs::read(&path) else {
            eprintln!("skipped: no {}", path.display());
            return;
        };
        // 1x1 CMYK pixel (C=0.2, M=0.5, Y=0.1, K=0.0).
        let px = [51u8, 128, 26, 0];
        let content = b"q /RelativeColorimetric ri 10 0 0 10 0 0 cm /Im0 Do Q\nq /Perceptual ri 10 0 0 10 20 0 cm /Im0 Do Q\nq /AbsoluteColorimetric ri 10 0 0 10 40 0 cm /Im0 Do Q\n";
        let mut b = Builder::new();
        b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2))]));
        b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
        b.add(
            3,
            V::dict(&[
                ("Type", V::name("Page")),
                ("Parent", V::Ref(2)),
                ("MediaBox", V::rect([0.0, 0.0, 100.0, 100.0])),
                ("Contents", V::Ref(4)),
                ("Resources", V::dict(&[("XObject", V::dict(&[("Im0", V::Ref(6))]))])),
            ]),
        );
        b.stream(4, &[], content);
        b.stream(5, &[("N", V::Int(4))], &icc);
        b.stream(
            6,
            &[
                ("Type", V::name("XObject")),
                ("Subtype", V::name("Image")),
                ("Width", V::Int(1)),
                ("Height", V::Int(1)),
                ("BitsPerComponent", V::Int(8)),
                ("ColorSpace", V::Arr(vec![V::name("ICCBased"), V::Ref(5)])),
            ],
            &px,
        );
        let doc = crate::Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let page = doc.load_page_list(0).unwrap();
        let imgs: Vec<[u8; 4]> = page
            .display_list()
            .entries
            .iter()
            .filter_map(|e| match &e.item {
                Item::Image { image, .. } => {
                    let b = image.base_pixels();
                    Some([b[0], b[1], b[2], b[3]])
                }
                _ => None,
            })
            .collect();
        assert_eq!(imgs.len(), 3, "{imgs:?}");
        assert_ne!(imgs[0], imgs[1], "RelativeColorimetric and Perceptual image pixels must differ: {imgs:?}");
        assert_ne!(imgs[0], imgs[2], "RelativeColorimetric and AbsoluteColorimetric image pixels must differ: {imgs:?}");
    }

    /// `cargo test --release -p pdfrust-scene bench_compose -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_compose() {
        let (w, h) = (8000usize, 6000usize);
        let src: Vec<u8> = (0..w * h * 3).map(|i| (i * 31 % 251) as u8).collect();
        let alpha: Vec<u8> = (0..w * h).map(|i| (i * 7 % 256) as u8).collect();
        // The previous alpha pass (division, branch on opaque pixels).
        let old = || {
            let mut out = PixelBuf::zeroed(w * h * 4);
            out.as_mut_slice().par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
                let srow = &src[y * w * 3..(y + 1) * w * 3];
                let px = row.as_chunks_mut::<4>().0;
                for (d, s) in px.iter_mut().zip(srow.as_chunks::<3>().0) {
                    *d = [s[0], s[1], s[2], 255];
                }
                let arow = &alpha[y * w..(y + 1) * w];
                for (x, d) in px.iter_mut().enumerate() {
                    let al = arow[x] as u32;
                    if al != 255 {
                        d[0] = ((d[0] as u32 * al + 127) / 255) as u8;
                        d[1] = ((d[1] as u32 * al + 127) / 255) as u8;
                        d[2] = ((d[2] as u32 * al + 127) / 255) as u8;
                        d[3] = al as u8;
                    }
                }
            });
            out
        };
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let a = old();
            let t_old = t.elapsed();
            let t = std::time::Instant::now();
            let b = compose_rgba(&src, w, h, 3, Some((&alpha, w, h)), w, h).unwrap();
            let t_new = t.elapsed();
            assert!(a.as_slice() == b.as_slice());
            println!("{w}x{h} RGB + alpha ({}): old {t_old:?}, new {t_new:?}", if b.is_mapped() { "mapped" } else { "heap" });
        }
    }

    #[test]
    fn deferral_budget() {
        let mut d = Deferral::new(100);
        assert_eq!(d.defer(1, 60, || None), None); // fits
        assert_eq!(d.defer(2, 60, || None), Some(0)); // over what is left
        assert_eq!(d.defer(2, 60, || panic!("asked again")), Some(0)); // same image again: same slot
        assert_eq!(d.defer(3, 40, || None), None); // the rest of the budget
        assert_eq!(d.defer(4, 1, || None), Some(1));
        let listed: Vec<(u128, u64)> = d.images.iter().map(|s| (s.key, s.pixels)).collect();
        assert_eq!(listed, vec![(2, 60), (4, 1)]);
    }

    /// Overprint simulation: in a PDF/X document a paint set to overprint is
    /// drawn in a Multiply group (inks mix), except black; the same content
    /// without the PDF/X output intent is drawn as it is.
    #[test]
    fn overprinting_paints_multiply_in_pdfx_documents() {
        use crate::testpdf::{Builder, V};
        let content = b"0 0 1 0 k 0 0 60 60 re f\n/GS0 gs 1 0 0 0 k 30 30 60 60 re f\n0 0 0 1 k 10 10 20 20 re f\n0 0 0 0 k 50 50 10 10 re f\n";
        let build = |pdfx: bool| {
            let mut b = Builder::new();
            let mut catalog = vec![("Type", V::name("Catalog")), ("Pages", V::Ref(2))];
            if pdfx {
                catalog.push((
                    "OutputIntents",
                    V::Arr(vec![V::dict(&[("Type", V::name("OutputIntent")), ("S", V::name("GTS_PDFX"))])]),
                ));
            }
            b.add(1, V::dict(&catalog));
            b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
            b.add(
                3,
                V::dict(&[
                    ("Type", V::name("Page")),
                    ("Parent", V::Ref(2)),
                    ("MediaBox", V::rect([0.0, 0.0, 100.0, 100.0])),
                    ("Contents", V::Ref(4)),
                    (
                        "Resources",
                        V::dict(&[(
                            "ExtGState",
                            V::dict(&[(
                                "GS0",
                                V::dict(&[("Type", V::name("ExtGState")), ("op", V::Bool(true)), ("OP", V::Bool(true)), ("OPM", V::Int(1))]),
                            )]),
                        )]),
                    ),
                ]),
            );
            b.stream(4, &[], content);
            crate::Document::from_bytes(Arc::new(b.finish(1))).unwrap()
        };
        let multiplies = |doc: &crate::Document| -> usize {
            let page = doc.load_page_list(0).unwrap();
            page.display_list()
                .entries
                .iter()
                .filter(|e| matches!(&e.item, Item::PushGroup { blend: BlendMode::Multiply, .. }))
                .count()
        };
        // Cyan and white overprint (two groups); the yellow before the
        // graphics state does not, the black is drawn as it is.
        assert_eq!(multiplies(&build(true)), 2);
        assert_eq!(multiplies(&build(false)), 0);
    }

    /// Every stroke outside patterns and Type 3 glyphs records the device
    /// width it may be widened to; which strokes are widened is decided when
    /// the page is encoded (`encode::adjust_stroke`: `0 w` always, others
    /// only with "Enhance thin lines").
    #[test]
    fn strokes_record_their_minimum_device_width() {
        use crate::testpdf::{Builder, V};
        let content = b"0 w 0 0 m 50 50 l S\n0.79 w 0 10 m 50 60 l S\n";
        let mut b = Builder::new();
        b.add(1, V::dict(&[("Type", V::name("Catalog")), ("Pages", V::Ref(2))]));
        b.add(2, V::dict(&[("Type", V::name("Pages")), ("Kids", V::Arr(vec![V::Ref(3)])), ("Count", V::Int(1))]));
        b.add(
            3,
            V::dict(&[
                ("Type", V::name("Page")),
                ("Parent", V::Ref(2)),
                ("MediaBox", V::rect([0.0, 0.0, 100.0, 100.0])),
                ("Contents", V::Ref(4)),
            ]),
        );
        b.stream(4, &[], content);
        let doc = crate::Document::from_bytes(Arc::new(b.finish(1))).unwrap();
        let page = doc.load_page_list(0).unwrap();
        let mins: Vec<f32> = page
            .display_list()
            .entries
            .iter()
            .filter_map(|e| match &e.item {
                Item::Stroke { min_width, .. } => Some(*min_width),
                _ => None,
            })
            .collect();
        assert_eq!(mins, vec![1.0, 1.0]);
        let widths: Vec<f64> = page
            .display_list()
            .entries
            .iter()
            .filter_map(|e| match &e.item {
                Item::Stroke { style, .. } => Some(page.display_list().strokes[*style as usize].width),
                _ => None,
            })
            .collect();
        assert_eq!(widths[0], 0.0, "a hairline keeps its zero width in the list");
        assert!((widths[1] - 0.79).abs() < 1e-6);
    }
}
