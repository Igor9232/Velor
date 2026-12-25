//! Deterministic synthetic documents for tests, examples and stress benchmarks.
//!
//! [`SyntheticSource`] implements [`PageSource`] without any PDF: every page
//! is generated from a seed and contains text-like rows of small rectangles
//! ("glyphs"), filled bezier blobs, stroked curves and a few gradients.
//! [`PageContent::encode_region`] culls by region like the real display list
//! does, so the cost of a tile is proportional to what the tile contains.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pdfrust_core::kurbo::{Affine, BezPath, Point, Rect, Size, Stroke};
use pdfrust_core::peniko::{Color, Fill, Gradient};
use pdfrust_core::vello::Scene;
use pdfrust_core::{CostGrid, DocLayout, PageContent, PageSource, Preflight, SourceError};

/// Parameters of a synthetic document.
#[derive(Debug, Clone)]
pub struct SyntheticConfig {
    pub page_count: usize,
    /// Size of every page in points (pages listed in `landscape_every` are rotated).
    pub page_size: Size,
    /// Every n-th page (n > 0) is landscape; 0 = never.
    pub landscape_every: usize,
    /// Display items per page.
    pub items_per_page: usize,
    /// Per-page overrides of the item count: `(page index, items)`.
    pub heavy_pages: Vec<(usize, usize)>,
    /// Artificial delay of every `load_page` call (simulates interpretation).
    pub load_delay: Duration,
    pub seed: u64,
    /// `fits_single_render` reports false when a region holds more items
    /// than this (a simple stand-in for the real Vello buffer estimate).
    pub max_items_per_render: usize,
    /// Load every page as a draft that `refine` completes (see [`DraftConfig`]).
    pub draft: Option<DraftConfig>,
    /// Answer `preflight` with a segment estimate and `cost_grid` with a
    /// grid (like the real display list), instead of the defaults (no
    /// estimate), so the engine plans splits and recognises blank regions.
    pub estimates: bool,
}

/// How a synthetic draft and its refined version differ.
///
/// Both versions paint the normal page content and, on top of it, `region`
/// in one solid colour: `draft_color` in the draft, `refined_color` in the
/// refined page. So a pixel inside `region` tells which content a texture
/// was rasterized from.
#[derive(Debug, Clone)]
pub struct DraftConfig {
    /// Page space (points).
    pub region: Rect,
    pub draft_color: Color,
    pub refined_color: Color,
    /// How long `refine` blocks.
    pub refine_delay: Duration,
    pub outcome: RefineOutcome,
    /// Added to the refined page's `byte_size` (the decoded images).
    pub refined_extra_bytes: usize,
}

impl Default for DraftConfig {
    fn default() -> Self {
        Self {
            region: Rect::new(100.0, 150.0, 400.0, 400.0),
            draft_color: Color::from_rgba8(128, 128, 128, 255),
            refined_color: Color::from_rgba8(200, 40, 40, 255),
            refine_delay: Duration::from_millis(300),
            outcome: RefineOutcome::Refined,
            refined_extra_bytes: 0,
        }
    }
}

/// What `refine` of a synthetic draft does after its delay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefineOutcome {
    /// Returns the refined page.
    Refined,
    /// Returns `None` (the draft stays final).
    GiveUp,
    /// Panics.
    Panic,
}

impl Default for SyntheticConfig {
    fn default() -> Self {
        Self {
            page_count: 10,
            page_size: Size::new(612.0, 792.0),
            landscape_every: 0,
            items_per_page: 2_000,
            heavy_pages: Vec::new(),
            load_delay: Duration::ZERO,
            seed: 1,
            max_items_per_render: 100_000,
            draft: None,
            estimates: false,
        }
    }
}

/// Path segments the estimates assume per synthetic item.
const SEGS_PER_ITEM: u64 = 5;

/// Height of the culling bands, points.
const BAND_H: f64 = 8.0;

static NEXT_ID: AtomicU64 = AtomicU64::new(0x5157_0000_0000);

/// A deterministic [`PageSource`] (see the module docs).
pub struct SyntheticSource {
    id: u64,
    config: SyntheticConfig,
    knobs: Arc<Knobs>,
    loads: AtomicUsize,
}

/// Runtime knobs shared with all loaded pages.
#[derive(Default)]
struct Knobs {
    /// Microseconds every `encode_region` call sleeps…
    encode_delay_us: AtomicU64,
    /// …when the transform scale is at least this (f64 bits).
    encode_delay_min_scale: AtomicU64,
    max_items_per_render: AtomicUsize,
    fits_calls: AtomicUsize,
    fits_false: AtomicUsize,
    refine_started: AtomicUsize,
    refine_finished: AtomicUsize,
    refine_running: AtomicUsize,
    refine_max_running: AtomicUsize,
}

impl SyntheticSource {
    pub fn new(config: SyntheticConfig) -> Arc<Self> {
        let knobs = Knobs::default();
        knobs.max_items_per_render.store(config.max_items_per_render, Ordering::Relaxed);
        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            config,
            knobs: Arc::new(knobs),
            loads: AtomicUsize::new(0),
        })
    }

    /// `(calls, false results)` of `fits_single_render` across all pages.
    pub fn fits_stats(&self) -> (usize, usize) {
        (self.knobs.fits_calls.load(Ordering::Relaxed), self.knobs.fits_false.load(Ordering::Relaxed))
    }

    pub fn config(&self) -> &SyntheticConfig {
        &self.config
    }

    /// Vertical layout with the default gap and margin.
    pub fn layout(&self) -> DocLayout {
        DocLayout::vertical(
            (0..self.page_count()).map(|i| self.page_size(i)),
            DocLayout::DEFAULT_GAP,
            DocLayout::DEFAULT_MARGIN,
        )
    }

    /// Make every `encode_region` whose transform scale is `>= min_scale`
    /// sleep for `delay` (affects already loaded pages too). Used to keep
    /// exact-scale tiles missing while previews still arrive.
    pub fn set_encode_delay(&self, delay: Duration, min_scale: f64) {
        self.knobs.encode_delay_min_scale.store(min_scale.to_bits(), Ordering::Relaxed);
        self.knobs.encode_delay_us.store(delay.as_micros() as u64, Ordering::Relaxed);
    }

    /// How many times `load_page` has been called.
    pub fn load_count(&self) -> usize {
        self.loads.load(Ordering::Relaxed)
    }

    /// How many times `PageContent::refine` has been called on a draft of
    /// this source (counted on entry, so a panicking call counts too).
    pub fn refine_count(&self) -> usize {
        self.knobs.refine_started.load(Ordering::Relaxed)
    }

    /// `refine` calls that returned (with `Some` or `None`).
    pub fn refines_finished(&self) -> usize {
        self.knobs.refine_finished.load(Ordering::Relaxed)
    }

    /// Most `refine` calls that were sleeping at the same time.
    pub fn max_concurrent_refines(&self) -> usize {
        self.knobs.refine_max_running.load(Ordering::Relaxed)
    }

    /// Build page `index` synchronously (no delay), as `load_page` returns
    /// it (a draft if the source is configured with one).
    pub fn build_page(&self, index: usize) -> SyntheticPage {
        self.generate_page(index, false)
    }

    /// The complete (refined) version of page `index`.
    pub fn build_refined_page(&self, index: usize) -> SyntheticPage {
        self.generate_page(index, true)
    }

    fn generate_page(&self, index: usize, refined: bool) -> SyntheticPage {
        let n = self
            .config
            .heavy_pages
            .iter()
            .find(|(p, _)| *p == index)
            .map(|(_, n)| *n)
            .unwrap_or(self.config.items_per_page);
        let mut p = SyntheticPage::generate(
            self.page_size(index),
            n,
            self.config.seed ^ (index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15),
            index,
            self.knobs.clone(),
            self.config.draft.clone().map(|d| (d, refined)),
        );
        p.estimates = self.config.estimates;
        p
    }
}

impl PageSource for SyntheticSource {
    fn id(&self) -> u64 {
        self.id
    }

    fn page_count(&self) -> usize {
        self.config.page_count
    }

    fn page_size(&self, index: usize) -> Size {
        let s = self.config.page_size;
        let n = self.config.landscape_every;
        if n > 0 && index % n == n - 1 {
            Size::new(s.height, s.width)
        } else {
            s
        }
    }

    fn load_page(&self, index: usize) -> Result<Arc<dyn PageContent>, SourceError> {
        if index >= self.config.page_count {
            return Err(SourceError::PageOutOfRange(index));
        }
        self.loads.fetch_add(1, Ordering::Relaxed);
        if !self.config.load_delay.is_zero() {
            std::thread::sleep(self.config.load_delay);
        }
        Ok(Arc::new(self.build_page(index)))
    }
}

#[derive(Clone)]
enum Geometry {
    Rect(Rect),
    Path(BezPath),
}

#[derive(Clone)]
enum Paint {
    Fill(Color),
    Stroke(Color, f64),
    Gradient(Box<Gradient>),
}

#[derive(Clone)]
struct Item {
    bbox: Rect,
    geometry: Geometry,
    paint: Paint,
}

/// The display list of one synthetic page.
pub struct SyntheticPage {
    /// Large items, drawn first, culled linearly.
    big: Vec<Item>,
    /// Small items bucketed by band of `bbox.y0`, sorted by `bbox.x0` within
    /// a band; culled with binary searches.
    small: Vec<Item>,
    band_start: Vec<u32>,
    max_small_h: f64,
    max_small_w: f64,
    bytes: usize,
    knobs: Arc<Knobs>,
    /// Solid rectangle painted over everything else.
    overlay: Option<(Rect, Color)>,
    /// Set on a draft: what `refine` needs to build the complete page.
    draft: Option<Box<Refine>>,
    /// See [`SyntheticConfig::estimates`].
    estimates: bool,
}

struct Refine {
    config: DraftConfig,
    size: Size,
    n: usize,
    seed: u64,
    page: usize,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.f()
    }
}

fn hue_color(h: f64, s: f64, l: f64, a: u8) -> Color {
    // HSL → sRGB bytes.
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = (h.rem_euclid(360.0)) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let q = |v: f64| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    Color::from_rgba8(q(r), q(g), q(b), a)
}

impl SyntheticPage {
    fn generate(
        size: Size,
        n: usize,
        seed: u64,
        page: usize,
        knobs: Arc<Knobs>,
        draft: Option<(DraftConfig, bool)>,
    ) -> Self {
        let mut rng = Rng(seed | 1);
        for _ in 0..4 {
            rng.next();
        }
        let (w, h) = (size.width, size.height);
        let m = 0.06 * w.min(h);
        let hue = (page as f64 * 37.0) % 360.0;
        let mut big = Vec::new();
        let mut small = Vec::new();

        // A few gradients: header band, a side box, a footer band.
        let header = Rect::new(m, m, w - m, m + 0.05 * h);
        let side = Rect::new(w * 0.62, h * 0.30, w - m, h * 0.42);
        let footer = Rect::new(m, h - m - 0.02 * h, w - m, h - m);
        for (i, r) in [header, side, footer].into_iter().enumerate() {
            if n < 3 + i {
                break;
            }
            let g = Gradient::new_linear(Point::new(r.x0, r.y0), Point::new(r.x1, r.y1))
                .with_stops([hue_color(hue, 0.7, 0.45, 255), hue_color(hue + 90.0, 0.7, 0.75, 255)]);
            big.push(Item { bbox: r, geometry: Geometry::Rect(r), paint: Paint::Gradient(Box::new(g)) });
        }
        let rest = n.saturating_sub(big.len());
        let n_shapes = rest * 6 / 100;
        let n_strokes = rest * 4 / 100;
        let n_glyphs = rest - n_shapes - n_strokes;

        let text = Rect::new(m, header.y1 + 0.02 * h, w - m, footer.y0 - 0.01 * h);
        let cell = ((text.area() * 0.85) / n_glyphs.max(1) as f64).sqrt().max(0.05);
        let cols = ((text.width() / cell).floor() as usize).max(1);
        let mut placed = 0;
        let mut i = 0usize;
        while placed < n_glyphs {
            let (row, col) = (i / cols, i % cols);
            i += 1;
            let y = text.y0 + row as f64 * cell;
            if y + cell > text.y1 + cell * 8.0 {
                break; // should not happen with the 0.85 fill factor
            }
            if rng.f() < 0.15 {
                continue; // word space
            }
            let x = text.x0 + col as f64 * cell;
            let gw = cell * rng.range(0.4, 0.8);
            let gh = cell * rng.range(0.55, 0.75);
            let r = Rect::new(x, y + cell - gh, x + gw, y + cell * 0.95);
            let shade = (rng.f() * 40.0) as u8;
            let color = if rng.f() < 0.03 { hue_color(hue, 0.8, 0.4, 255) } else {
                Color::from_rgba8(30 + shade, 30 + shade, 38 + shade, 255)
            };
            small.push(Item { bbox: r, geometry: Geometry::Rect(r), paint: Paint::Fill(color) });
            placed += 1;
        }

        for _ in 0..n_shapes {
            let s = cell * rng.range(2.0, 6.0);
            let cx = rng.range(text.x0 + s, text.x1 - s);
            let cy = rng.range(text.y0 + s, text.y1 - s);
            let mut p = BezPath::new();
            let k = s * 0.55;
            p.move_to((cx + s, cy));
            p.curve_to((cx + s, cy + k), (cx + k, cy + s * rng.range(0.8, 1.2)), (cx, cy + s));
            p.curve_to((cx - k, cy + s), (cx - s * rng.range(0.8, 1.2), cy + k), (cx - s, cy));
            p.curve_to((cx - s, cy - k), (cx - k, cy - s), (cx, cy - s * rng.range(0.8, 1.2)));
            p.curve_to((cx + k, cy - s), (cx + s, cy - k), (cx + s, cy));
            p.close_path();
            let bbox = pdfrust_core::kurbo::Shape::bounding_box(&p);
            let color = hue_color(hue + rng.range(-60.0, 60.0), 0.75, 0.55, 150);
            small.push(Item { bbox, geometry: Geometry::Path(p), paint: Paint::Fill(color) });
        }

        for _ in 0..n_strokes {
            let len = cell * rng.range(3.0, 10.0);
            let x0 = rng.range(text.x0, text.x1 - len);
            let y0 = rng.range(text.y0, text.y1 - len * 0.5);
            let mut p = BezPath::new();
            p.move_to((x0, y0));
            p.curve_to(
                (x0 + len * 0.3, y0 - len * rng.range(0.0, 0.4)),
                (x0 + len * 0.7, y0 + len * rng.range(0.0, 0.4)),
                (x0 + len, y0 + len * rng.range(-0.2, 0.2)),
            );
            let width = cell * rng.range(0.08, 0.25);
            let bbox = pdfrust_core::kurbo::Shape::bounding_box(&p).inflate(width, width);
            let color = hue_color(220.0 + rng.range(-20.0, 20.0), 0.6, 0.35, 255);
            small.push(Item { bbox, geometry: Geometry::Path(p), paint: Paint::Stroke(color, width) });
        }

        // Spatial index: items bucketed into horizontal bands by `y0`, sorted
        // by `x0` inside a band. Paint order is (band, x0) everywhere, so it
        // is identical for every region.
        let n_bands = ((h / BAND_H).ceil() as usize).max(1);
        let band = |y: f64| ((y / BAND_H).floor().max(0.0) as usize).min(n_bands - 1);
        small.sort_by(|a, b| band(a.bbox.y0).cmp(&band(b.bbox.y0)).then(a.bbox.x0.total_cmp(&b.bbox.x0)));
        let mut band_start = vec![0u32; n_bands + 1];
        for it in &small {
            band_start[band(it.bbox.y0) + 1] += 1;
        }
        for b in 0..n_bands {
            band_start[b + 1] += band_start[b];
        }
        let max_small_h = small.iter().fold(0.0_f64, |m, it| m.max(it.bbox.height()));
        let max_small_w = small.iter().fold(0.0_f64, |m, it| m.max(it.bbox.width()));
        let path_bytes = |it: &Item| match &it.geometry {
            Geometry::Path(p) => std::mem::size_of_val(p.elements()),
            Geometry::Rect(_) => 0,
        };
        let bytes = (big.len() + small.len()) * std::mem::size_of::<Item>()
            + big.iter().chain(small.iter()).map(path_bytes).sum::<usize>()
            + big.len() * 256;
        let mut bytes = bytes + band_start.len() * 4;
        let (overlay, draft) = match draft {
            None => (None, None),
            Some((cfg, true)) => {
                bytes += cfg.refined_extra_bytes;
                (Some((cfg.region, cfg.refined_color)), None)
            }
            Some((cfg, false)) => (
                Some((cfg.region, cfg.draft_color)),
                Some(Box::new(Refine { config: cfg, size, n, seed, page })),
            ),
        };
        Self { big, small, band_start, max_small_h, max_small_w, bytes, knobs, overlay, draft, estimates: false }
    }

    /// Bounding boxes of everything `encode_region(region, ..)` draws.
    fn for_each_bbox(&self, region: Rect, mut f: impl FnMut(&Rect)) {
        let hits = |b: &Rect| b.x1 > region.x0 && b.x0 < region.x1 && b.y1 > region.y0 && b.y0 < region.y1;
        for it in self.big.iter().filter(|it| hits(&it.bbox)) {
            f(&it.bbox);
        }
        let n_bands = self.band_start.len() - 1;
        let band = |y: f64| ((y / BAND_H).floor().max(0.0) as usize).min(n_bands - 1);
        if region.y1 > region.y0 - self.max_small_h {
            for b in band(region.y0 - self.max_small_h)..=band(region.y1) {
                let items = &self.small[self.band_start[b] as usize..self.band_start[b + 1] as usize];
                let start = items.partition_point(|it| it.bbox.x0 < region.x0 - self.max_small_w);
                for it in &items[start..] {
                    if it.bbox.x0 >= region.x1 {
                        break;
                    }
                    if hits(&it.bbox) {
                        f(&it.bbox);
                    }
                }
            }
        }
        if let Some((r, _)) = self.overlay {
            if hits(&r) {
                f(&r);
            }
        }
    }

    fn draw(item: &Item, scene: &mut Scene, transform: Affine) {
        match (&item.paint, &item.geometry) {
            (Paint::Fill(c), Geometry::Rect(r)) => scene.fill(Fill::NonZero, transform, *c, None, r),
            (Paint::Fill(c), Geometry::Path(p)) => scene.fill(Fill::NonZero, transform, *c, None, p),
            (Paint::Stroke(c, w), Geometry::Rect(r)) => {
                scene.stroke(&Stroke::new(*w), transform, *c, None, r)
            }
            (Paint::Stroke(c, w), Geometry::Path(p)) => {
                scene.stroke(&Stroke::new(*w), transform, *c, None, p)
            }
            (Paint::Gradient(g), Geometry::Rect(r)) => {
                scene.fill(Fill::NonZero, transform, g.as_ref(), None, r)
            }
            (Paint::Gradient(g), Geometry::Path(p)) => {
                scene.fill(Fill::NonZero, transform, g.as_ref(), None, p)
            }
        }
    }

    /// Number of items whose bbox intersects `region` (for tests).
    pub fn count_in(&self, region: Rect) -> usize {
        let mut scene = Scene::new();
        self.encode_inner(&mut scene, region, Affine::IDENTITY, false)
    }

    fn encode_inner(&self, scene: &mut Scene, region: Rect, transform: Affine, draw: bool) -> usize {
        let hits = |b: &Rect| b.x1 > region.x0 && b.x0 < region.x1 && b.y1 > region.y0 && b.y0 < region.y1;
        let mut count = 0;
        for it in &self.big {
            if hits(&it.bbox) {
                count += 1;
                if draw {
                    Self::draw(it, scene, transform);
                }
            }
        }
        let n_bands = self.band_start.len() - 1;
        let band = |y: f64| ((y / BAND_H).floor().max(0.0) as usize).min(n_bands - 1);
        if region.y1 <= region.y0 - self.max_small_h {
            return count;
        }
        for b in band(region.y0 - self.max_small_h)..=band(region.y1) {
            let items = &self.small[self.band_start[b] as usize..self.band_start[b + 1] as usize];
            let start = items.partition_point(|it| it.bbox.x0 < region.x0 - self.max_small_w);
            for it in &items[start..] {
                if it.bbox.x0 >= region.x1 {
                    break;
                }
                if hits(&it.bbox) {
                    count += 1;
                    if draw {
                        Self::draw(it, scene, transform);
                    }
                }
            }
        }
        if let Some((r, c)) = self.overlay {
            if draw && hits(&r) {
                scene.fill(Fill::NonZero, transform, c, None, &r);
            }
        }
        count
    }
}

impl PageContent for SyntheticPage {
    fn encode_region(&self, scene: &mut Scene, region: Rect, transform: Affine) {
        let delay = self.knobs.encode_delay_us.load(Ordering::Relaxed);
        if delay > 0 {
            let min_scale = f64::from_bits(self.knobs.encode_delay_min_scale.load(Ordering::Relaxed));
            let scale = transform.as_coeffs()[0].hypot(transform.as_coeffs()[1]);
            if scale >= min_scale {
                std::thread::sleep(Duration::from_micros(delay));
            }
        }
        self.encode_inner(scene, region, transform, true);
    }

    fn fits_single_render(&self, region: Rect, _transform: Affine) -> bool {
        self.knobs.fits_calls.fetch_add(1, Ordering::Relaxed);
        let max = self.knobs.max_items_per_render.load(Ordering::Relaxed);
        let fits = self.count_in(region) <= max;
        if !fits {
            self.knobs.fits_false.fetch_add(1, Ordering::Relaxed);
        }
        fits
    }

    fn preflight(&self, region: Rect, transform: Affine) -> Preflight {
        let fits = self.fits_single_render(region, transform);
        let segments = self.estimates.then(|| {
            let mut n = 0u64;
            self.for_each_bbox(region, |_| n += SEGS_PER_ITEM);
            n
        });
        Preflight { fits, segments, small: false }
    }

    fn cost_grid(&self, region: Rect, transform: Affine, cols: u32, rows: u32) -> Option<CostGrid> {
        if !self.estimates {
            return None;
        }
        let (cols, rows) = (cols.max(1), rows.max(1));
        let device = transform.transform_rect_bbox(region);
        let mut segments = vec![0.0f32; (cols * rows) as usize];
        let (fx, fy) = (cols as f64 / device.width().max(1e-9), rows as f64 / device.height().max(1e-9));
        let cell = |v: f64, f: f64, n: u32| ((v * f).floor().max(0.0) as u32).min(n - 1);
        self.for_each_bbox(region, |b| {
            let d = transform.transform_rect_bbox(*b).intersect(device);
            if d.width() < 0.0 || d.height() < 0.0 {
                return;
            }
            let (c0, c1) = (cell(d.x0 - device.x0, fx, cols), cell(d.x1 - device.x0, fx, cols));
            let (r0, r1) = (cell(d.y0 - device.y0, fy, rows), cell(d.y1 - device.y0, fy, rows));
            let share = SEGS_PER_ITEM as f32 / ((c1 - c0 + 1) * (r1 - r0 + 1)) as f32;
            for r in r0..=r1 {
                for c in c0..=c1 {
                    segments[(r * cols + c) as usize] += share;
                }
            }
        });
        Some(CostGrid { cols, rows, segments })
    }

    fn is_draft(&self) -> bool {
        self.draft.is_some()
    }

    fn refine(&self) -> Option<Arc<dyn PageContent>> {
        let d = self.draft.as_ref()?;
        self.knobs.refine_started.fetch_add(1, Ordering::Relaxed);
        let running = self.knobs.refine_running.fetch_add(1, Ordering::AcqRel) + 1;
        self.knobs.refine_max_running.fetch_max(running, Ordering::AcqRel);
        std::thread::sleep(d.config.refine_delay);
        self.knobs.refine_running.fetch_sub(1, Ordering::AcqRel);
        match d.config.outcome {
            RefineOutcome::Panic => panic!("synthetic refine of page {} panics (as configured)", d.page),
            RefineOutcome::GiveUp => {
                self.knobs.refine_finished.fetch_add(1, Ordering::Relaxed);
                None
            }
            RefineOutcome::Refined => {
                let mut full = SyntheticPage::generate(
                    d.size,
                    d.n,
                    d.seed,
                    d.page,
                    self.knobs.clone(),
                    Some((d.config.clone(), true)),
                );
                full.estimates = self.estimates;
                self.knobs.refine_finished.fetch_add(1, Ordering::Relaxed);
                Some(Arc::new(full))
            }
        }
    }

    fn byte_size(&self) -> usize {
        self.bytes
    }

    fn item_count(&self) -> usize {
        self.big.len() + self.small.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_and_culled() {
        let src = SyntheticSource::new(SyntheticConfig { items_per_page: 5000, ..Default::default() });
        let a = src.build_page(3);
        let b = src.build_page(3);
        assert_eq!(a.item_count(), b.item_count());
        assert!(a.item_count() >= 4900, "{}", a.item_count());
        let all = a.count_in(Rect::new(-1.0, -1.0, 1e4, 1e4));
        assert_eq!(all, a.item_count());
        let part = a.count_in(Rect::new(0.0, 300.0, 612.0, 400.0));
        assert!(part > 0 && part < all / 4, "{part} of {all}");
        assert_eq!(a.count_in(Rect::new(700.0, 0.0, 800.0, 800.0)), 0);
    }
}
