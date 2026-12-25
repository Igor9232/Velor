//! Background side of the engine: the worker pool (page loading, tile scene
//! encoding) and the raster thread (owner of the `vello::Renderer`).
//!
//! All coordination goes through [`Shared::sched`], a mutex that is only ever
//! held for short bookkeeping (never across `load_page`, encoding or GPU work).

use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use parking_lot::{Condvar, Mutex};
use pdfrust_core::kurbo::{Affine, Rect};
use pdfrust_core::vello::{self, Scene};
use pdfrust_core::{peniko, wgpu, PageContent, PageSource, Preflight};

use crate::compositor::texture_bind_group;
use crate::diag::{self, St};
use crate::plan::{self, PxRect, Sat, MAX_RENDER_PX, MIN_PIECE};
use crate::Gpu;

/// GPU time one raster job (batch of submissions) should stay under. The GPU
/// is not preemptible: this bounds how long a present can be delayed.
const TARGET_JOB_MS: f32 = 3.0;
/// Fixed GPU cost assumed per Vello render (its dispatch chain), ms.
const PIECE_OVERHEAD_MS: f32 = 0.15;
/// Draft refinements running at the same time. Each one is internally
/// parallel and can hold several GB of transient memory.
pub(crate) const MAX_REFINES: usize = 2;
/// Bounds of the per-piece path segment budget (the upper one also keeps
/// pieces well inside Vello's fixed-size intermediate buffers).
const SEG_BUDGET_MIN: f32 = 8_000.0;
const SEG_BUDGET_MAX: f32 = 400_000.0;
/// Initial GPU cost estimate per (weighted) path segment, ms.
const COST_START: f32 = 2e-5;
/// Initial density (segments per pixel) at which the cost per segment
/// doubles; conservative, from measurements on an RTX 5070 (q ≈ 1.4 r). Too
/// optimistic a start lets the first pieces of a dense page run long, since
/// they are encoded before any GPU job of that page has been measured.
const DENSITY_K: f32 = 0.7;
/// `r` is learned from batches below this density, `q` from denser ones.
const LEARN_MAX_DENSITY: f32 = 2.0;
/// Density beyond which a segment stops getting more expensive. Measured on
/// an RTX 5070 with pieces of 5 to 20 segments per pixel (a 150 000 shape
/// poster at preview size): about 1e-4 ms per segment, which the model
/// gives at a density of 3. Without the cap such pieces were estimated at
/// 2.6 times their real cost and a 512 px preview was cut into 700 pieces,
/// whose fixed per-render overhead then dominated.
const DENSITY_CAP: f32 = 3.0;
/// Batches with fewer segments than this are too noisy to learn from.
const LEARN_MIN_SEGS: u64 = 5_000;
/// A visible page with at least this many display items is "dense": its
/// whole-page preview costs far more than a few exact tiles of it.
const DENSE_ITEMS: usize = 20_000;
/// On a dense page, the preview waits for the visible exact tiles when those
/// cover at most this fraction of the page (it is then clearly the more
/// expensive of the two: its cost scales with the whole page).
const PREVIEW_LAST_FRACTION: f64 = 0.25;
/// Scratch render targets the raster thread rotates through (piece copies
/// into tile textures are submitted together once a slot is reused).
const SCRATCH_SLOTS: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct TileKey {
    pub doc: u64,
    pub page: u32,
    /// `round(log2(scale) * SCALE_STEPS)`.
    pub scale: i32,
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum JobKey {
    Tile(TileKey),
    Preview { doc: u64, page: u32 },
}

impl JobKey {
    pub fn page(&self) -> u32 {
        match self {
            JobKey::Tile(t) => t.page,
            JobKey::Preview { page, .. } => *page,
        }
    }
}

/// What to rasterize: a `width × height` texture whose pixel (0, 0) is page
/// pixel `origin` at `scale` pixels per point.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RasterSpec {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub origin: (f64, f64),
    /// Page size in points (for density estimates).
    pub page_w: f64,
    pub page_h: f64,
}

impl RasterSpec {
    fn transform(&self, x0: u32, y0: u32) -> Affine {
        Affine::translate((-(self.origin.0 + x0 as f64), -(self.origin.1 + y0 as f64)))
            * Affine::scale(self.scale)
    }
    fn region(&self, x0: u32, y0: u32, x1: u32, y1: u32) -> Rect {
        let s = self.scale;
        let m = 1.0 / s; // one pixel of margin for antialiasing bleed
        Rect::new(
            (self.origin.0 + x0 as f64) / s - m,
            (self.origin.1 + y0 as f64) / s - m,
            (self.origin.0 + x1 as f64) / s + m,
            (self.origin.1 + y1 as f64) / s + m,
        )
    }
    /// Page region whose device box under `transform(0, 0)` is exactly
    /// `(0, 0, x1, y1)` (no margin): the area a cost grid covers.
    fn grid_region(&self, x1: u32, y1: u32) -> Rect {
        let s = self.scale;
        Rect::new(
            self.origin.0 / s,
            self.origin.1 / s,
            (self.origin.0 + x1 as f64) / s,
            (self.origin.1 + y1 as f64) / s,
        )
    }
    /// Fraction of the page this target covers.
    fn page_fraction(&self) -> f64 {
        let s2 = self.scale * self.scale;
        (self.width as f64 * self.height as f64 / (self.page_w * self.page_h * s2).max(1e-9)).min(1.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Wish {
    pub key: JobKey,
    pub spec: RasterSpec,
}

/// A pooled GPU texture with its bind group. VRAM accounting is automatic.
pub(crate) struct Tex {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub bind_group: wgpu::BindGroup,
    pub width: u32,
    pub height: u32,
    vram: Arc<AtomicU64>,
}

impl Tex {
    pub fn bytes(&self) -> u64 {
        self.width as u64 * self.height as u64 * 4
    }
}

impl Drop for Tex {
    fn drop(&mut self) {
        self.vram.fetch_sub(self.bytes(), Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub(crate) struct TexFactory {
    pub device: wgpu::Device,
    pub layout: wgpu::BindGroupLayout,
    /// Tile, preview and pool textures (what `vram_budget` limits).
    pub vram: Arc<AtomicU64>,
    /// The raster thread's scratch render targets (bounded on their own,
    /// see [`Scratch`]; outside `vram_budget` so they can never starve it).
    pub scratch: Arc<AtomicU64>,
    pub peak: Arc<AtomicU64>,
    /// The device's `max_texture_dimension_2d`.
    pub max_dim: u32,
}

/// `(w, h)` clamped to what a device with `max_dim` can create (never 0).
pub(crate) fn clamp_dims(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    let m = max_dim.max(1);
    (w.clamp(1, m), h.clamp(1, m))
}

impl TexFactory {
    /// A tile / preview texture (counted in `vram`).
    pub fn create(&self, width: u32, height: u32) -> Tex {
        self.create_in(&self.vram, width, height)
    }

    /// A scratch render target (counted in `scratch`).
    fn create_scratch(&self, width: u32, height: u32) -> Tex {
        self.create_in(&self.scratch, width, height)
    }

    fn create_in(&self, counter: &Arc<AtomicU64>, width: u32, height: u32) -> Tex {
        // Zero-sized or over-limit textures are a wgpu validation error (an
        // invalid texture at best). Callers size their targets within the
        // limit; this is the last line of defence.
        let (w, h) = clamp_dims(width, height, self.max_dim);
        if (w, h) != (width, height) {
            log::error!("texture {width}x{height} clamped to {w}x{h} (device limit {})", self.max_dim);
        }
        let (width, height) = (w, h);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pdfrust tile"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            // RENDER_ATTACHMENT: cleared to paper white by a render pass when
            // blank pieces of a split tile are skipped.
            usage: wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = texture_bind_group(&self.device, &self.layout, &view);
        let bytes = width as u64 * height as u64 * 4;
        counter.fetch_add(bytes, Ordering::Relaxed);
        let now = self.vram.load(Ordering::Relaxed) + self.scratch.load(Ordering::Relaxed);
        self.peak.fetch_max(now, Ordering::Relaxed);
        Tex { texture, view, bind_group, width, height, vram: counter.clone() }
    }
}

/// Free textures waiting for reuse, by size.
#[derive(Default)]
pub(crate) struct TexPool {
    free: HashMap<(u32, u32), Vec<Tex>>,
    pub free_bytes: u64,
}

impl TexPool {
    pub fn take(&mut self, w: u32, h: u32) -> Option<Tex> {
        let t = self.free.get_mut(&(w, h))?.pop()?;
        self.free_bytes -= t.bytes();
        Some(t)
    }

    pub fn put(&mut self, t: Tex) {
        self.free_bytes += t.bytes();
        self.free.entry((t.width, t.height)).or_default().push(t);
    }

    /// Remove free textures (other sizes than `keep` first) until `need`
    /// bytes are released or nothing is left. Returns them for dropping
    /// outside the lock.
    pub fn release(&mut self, need: u64, keep: Option<(u32, u32)>, out: &mut Vec<Tex>) -> u64 {
        let mut freed = 0;
        for pass in 0..2 {
            for (size, list) in self.free.iter_mut() {
                if pass == 0 && Some(*size) == keep {
                    continue;
                }
                while freed < need {
                    match list.pop() {
                        Some(t) => {
                            freed += t.bytes();
                            out.push(t);
                        }
                        None => break,
                    }
                }
            }
        }
        self.free_bytes -= freed;
        self.free.retain(|_, l| !l.is_empty());
        freed
    }

    /// Keep at most `max_per_size` free textures of each size.
    pub fn trim(&mut self, max_per_size: usize, out: &mut Vec<Tex>) {
        for list in self.free.values_mut() {
            while list.len() > max_per_size {
                let t = list.pop().unwrap();
                self.free_bytes -= t.bytes();
                out.push(t);
            }
        }
        self.free.retain(|_, l| !l.is_empty());
    }

    pub fn drain(&mut self, out: &mut Vec<Tex>) {
        for (_, list) in self.free.drain() {
            out.extend(list);
        }
        self.free_bytes = 0;
    }
}

/// One cached page: content, its heap bytes, its file-backed bytes, LRU tick.
struct PageEntry {
    content: Arc<dyn PageContent>,
    ram: u64,
    mapped: u64,
    tick: u64,
}

/// Cached page display lists. RAM (`byte_size() - mapped_bytes()`) and
/// file-backed memory (`mapped_bytes()`, pixels the system can page out to
/// their temporary file) are budgeted separately.
#[derive(Default)]
pub(crate) struct PageCache {
    map: HashMap<u32, PageEntry>,
    /// Heap bytes held.
    pub bytes: u64,
    /// File-backed bytes held.
    pub mapped: u64,
    tick: u64,
}

/// The two page cache budgets, in bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageBudget {
    pub ram: u64,
    pub mapped: u64,
}

impl PageCache {
    fn get(&mut self, page: u32) -> Option<Arc<dyn PageContent>> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(&page).map(|e| {
            e.tick = tick;
            e.content.clone()
        })
    }

    fn contains(&self, page: u32) -> bool {
        self.map.contains_key(&page)
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether `page` currently holds exactly `content` (same allocation).
    fn holds(&self, page: u32, content: &Arc<dyn PageContent>) -> bool {
        self.map
            .get(&page)
            .is_some_and(|e| Arc::as_ptr(&e.content) as *const () == Arc::as_ptr(content) as *const ())
    }

    /// Content of `page` without touching the LRU order.
    fn peek(&self, page: u32) -> Option<Arc<dyn PageContent>> {
        self.map.get(&page).map(|e| e.content.clone())
    }

    fn peek_ref(&self, page: u32) -> Option<&Arc<dyn PageContent>> {
        self.map.get(&page).map(|e| &e.content)
    }

    /// Take `page` out of the cache (see [`Sched::replace_pages`]).
    fn remove(&mut self, page: u32) -> Option<Arc<dyn PageContent>> {
        let e = self.map.remove(&page)?;
        self.bytes -= e.ram;
        self.mapped -= e.mapped;
        Some(e.content)
    }

    /// Insert (or replace) and evict least recently used pages while either
    /// budget is exceeded (for the file-backed budget, only pages holding
    /// file-backed memory are candidates). Evicted pages and the replaced
    /// content of `page` are returned so they can be dropped outside the lock.
    fn insert(&mut self, page: u32, content: Arc<dyn PageContent>, budget: PageBudget) -> Evicted {
        self.tick += 1;
        let total = content.byte_size() as u64;
        let mapped = (content.mapped_bytes() as u64).min(total);
        let ram = total - mapped;
        let mut out = Evicted::default();
        if let Some(old) = self.map.insert(page, PageEntry { content, ram, mapped, tick: self.tick }) {
            self.bytes -= old.ram;
            self.mapped -= old.mapped;
            out.replaced = Some(old.content);
        }
        self.bytes += ram;
        self.mapped += mapped;
        loop {
            let over_ram = self.bytes > budget.ram;
            let over_mapped = self.mapped > budget.mapped;
            if !(over_ram || over_mapped) {
                break;
            }
            let victim = self
                .map
                .iter()
                .filter(|(p, e)| **p != page && ((over_ram && e.ram > 0) || (over_mapped && e.mapped > 0)))
                .min_by_key(|(_, e)| e.tick)
                .map(|(p, _)| *p);
            let Some(victim) = victim else { break };
            let e = self.map.remove(&victim).unwrap();
            self.bytes -= e.ram;
            self.mapped -= e.mapped;
            out.pages.push((victim, e.content));
        }
        out
    }

    /// Take out the least recently used pages more than `near` pages away
    /// from `center` until at most `ram` heap bytes are held (idle trim).
    /// File-backed pixels stay: the system reclaims those by itself.
    fn shrink(&mut self, ram: u64, center: f64, near: f64) -> Vec<(u32, Arc<dyn PageContent>)> {
        let mut far: Vec<(u64, u32)> = self
            .map
            .iter()
            .filter(|(p, e)| e.ram > 0 && (f64::from(**p) - center).abs() > near)
            .map(|(p, e)| (e.tick, *p))
            .collect();
        far.sort_unstable();
        let mut out = Vec::new();
        for (_, p) in far {
            if self.bytes <= ram {
                break;
            }
            out.extend(self.remove(p).map(|c| (p, c)));
        }
        out
    }
}

/// What [`PageCache::insert`] removed (dropped outside the lock).
#[derive(Default)]
pub(crate) struct Evicted {
    pages: Vec<(u32, Arc<dyn PageContent>)>,
    replaced: Option<Arc<dyn PageContent>>,
}

/// Per-page content state mirrored for the UI thread (which only ever
/// `try_lock`s it). Updated while holding the scheduler lock, so it always
/// matches [`Sched`]; `Shared::content_gen` counts the updates.
#[derive(Default, Clone)]
pub(crate) struct ContentView {
    /// Content revision per page (absent = 0). Bumped every time the cached
    /// content of a page is replaced by a refined version: textures
    /// rasterized from an older revision are stale.
    pub revs: HashMap<u32, u32>,
    /// Pages whose cached content is a draft waiting for (or undergoing)
    /// refinement.
    pub drafts: HashSet<u32>,
}

/// A draft page to refine.
pub(crate) struct RefineJob {
    page: u32,
    draft: Arc<dyn PageContent>,
    epoch: u64,
}

/// The engine's two thread pools (both below normal priority).
///
/// Refinement runs on its own pool: `refine()` blocks for seconds and is
/// parallel inside the *current* rayon pool, and every thread of the work
/// pool runs a pump loop. The refine pool has threads beyond its refine
/// loops for that inner parallelism (and for dropping large garbage).
#[derive(Clone)]
pub(crate) struct Pools {
    pub work: Arc<rayon::ThreadPool>,
    pub refine: Arc<rayon::ThreadPool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Stage {
    Encoding,
    Ready,
    Raster,
    Sent,
}

pub(crate) struct Piece {
    scene: Scene,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    /// Vello's small buffers are enough (`Preflight::small`).
    small: bool,
}

pub(crate) struct Encoded {
    epoch: u64,
    /// Content revision of the page the scene was encoded from.
    rev: u32,
    wish: Wish,
    pieces: Vec<Piece>,
    /// Texture of a job that was preempted after some of its pieces.
    tex: Option<Tex>,
    /// GPU time already spent on this job, ms.
    gpu_ms: f32,
    /// Blank pieces were skipped: the texture must be cleared to paper white
    /// before the other pieces are copied into it.
    clear: bool,
}

enum Preempt {
    Continue,
    /// A better-ranked job is ready: put this one back.
    Yield,
    /// No longer wished for (or a new document): drop it.
    Abort,
    /// Its GPU work did not complete (render error, GPU timeout): the
    /// texture is incomplete and must not be delivered.
    Failed,
}

/// Return a texture to the pool (it holds nothing of value).
fn recycle_tex(shared: &Shared, tex: Tex) {
    let mut pool = shared.pool.lock();
    pool.put(tex);
    shared.pool_free.store(pool.free_bytes, Ordering::Relaxed);
}

/// Preemption point between GPU batches of a multi-piece job.
fn check_preempt(shared: &Shared, job_key: &JobKey, epoch: u64, rev: u32) -> Preempt {
    let s = shared.sched.lock();
    if s.shutdown || s.epoch != epoch || s.rev(job_key.page()) != rev {
        return Preempt::Abort;
    }
    let Some(&mine) = s.rank.get(job_key) else { return Preempt::Abort };
    let better = s.ready.iter().any(|e| e.epoch == epoch && s.rank.get(&e.wish.key).is_some_and(|&r| r < mine));
    if better {
        Preempt::Yield
    } else {
        Preempt::Continue
    }
}

/// A tile or preview whose planned pieces are encoded in parallel by the
/// pump loops (see [`PieceTask`]). The pump that finishes the last piece
/// hands the result on.
pub(crate) struct SplitJob {
    wish: Wish,
    epoch: u64,
    rev: u32,
    content: Arc<dyn PageContent>,
    cost: CostModel,
    t0: Instant,
    state: Mutex<SplitState>,
}

#[derive(Default)]
struct SplitState {
    /// Pieces per planned leaf, by leaf index.
    done: Vec<(u32, Vec<Piece>)>,
    left: u32,
    failed: bool,
    abandoned: bool,
    cpu_ms: f64,
    prof: EncodeProfile,
}

/// One planned leaf of a [`SplitJob`], waiting in [`Sched::pieces`].
pub(crate) struct PieceTask {
    job: Arc<SplitJob>,
    idx: u32,
    rect: PxRect,
}

/// Bookkeeping shared by the UI thread, the workers and the raster thread.
#[derive(Default)]
pub(crate) struct Sched {
    pub epoch: u64,
    pub source: Option<Arc<dyn PageSource>>,
    /// Bumped whenever `source` is replaced (new document or an edit): a
    /// page load tells by it whether its source is still the current one.
    /// (Not by the source's address: a freed source's allocation can be
    /// reused by its successor.)
    pub source_gen: u64,
    /// Failed GPU renders per key (Vello error, GPU timeout); the page is
    /// marked failed after [`MAX_RENDER_ATTEMPTS`].
    pub render_failures: HashMap<JobKey, u32>,
    /// Uncached things the UI wants, best first.
    pub wishes: Vec<Wish>,
    pub rank: HashMap<JobKey, u32>,
    /// The first `n_visible` wishes are for what is on screen (visible
    /// pages' previews and visible exact tiles); the rest is prefetch.
    pub n_visible: u32,
    pub active: HashMap<JobKey, Stage>,
    pub loading: HashSet<u32>,
    pub failed: HashSet<u32>,
    pub pages: PageCache,
    pub ready: Vec<Encoded>,
    pub encoding: usize,
    pub shutdown: bool,
    /// Content revision per page (see [`ContentView::revs`]).
    pub revs: HashMap<u32, u32>,
    /// Pages whose cached content is a draft not handed to a refine yet.
    pub refine_pending: HashSet<u32>,
    /// Pages in the order the UI wants them refined (visible first).
    pub interest: Vec<u32>,
    /// Planned pieces of split jobs waiting for a pump.
    pub pieces: VecDeque<PieceTask>,
    /// What the raster thread should do with its Vello renderer (set by the
    /// UI; notify `raster_cv` after unlocking).
    pub renderer: RendererWish,
}

/// What the UI asks of the raster thread's Vello renderer. The renderer is
/// made on demand: its pipelines cost the driver ~95 MB of private memory
/// and its buffer pool ~165 MB of GPU memory (Vello's fixed-size bump
/// buffers), so a reader without a document never makes one and an idle
/// one gives it back.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RendererWish {
    /// Keep what there is (made by the first job if none).
    #[default]
    Keep,
    /// Make it now, before the first job is ready: a document is coming,
    /// or the view moved after an idle trim (the renderer is made while the
    /// first tiles are being encoded).
    Warm,
    /// Drop it and the scratch targets (idle trim, no document).
    Release,
}

/// Pixels of a stored preview to upload into a texture.
pub(crate) struct Seed {
    pub epoch: u64,
    pub key: JobKey,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Finished whole-page preview pixels read back from the GPU
/// (see `Engine::set_preview_capture`).
#[derive(Clone)]
pub struct PreviewPixels {
    pub page: u32,
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// Which previews the raster thread reads back, for one document.
pub(crate) struct CaptureSpec {
    pub epoch: u64,
    pub filter: Arc<dyn Fn(u32) -> bool + Send + Sync>,
}

/// Work for the GPU helper thread (see [`helper_main`]).
pub(crate) enum HelperMsg {
    Seed(Seed),
    Capture(CaptureJob),
}

/// A copy of a preview into a mappable buffer, submitted, waiting to map.
pub(crate) struct CaptureJob {
    epoch: u64,
    page: u32,
    width: u32,
    height: u32,
    padded: u32,
    buffer: wgpu::Buffer,
}

/// Everything removed from [`Sched`] by a reset, to be dropped off-thread.
pub(crate) struct Garbage {
    _pages: PageCache,
    _ready: Vec<Encoded>,
    _pieces: VecDeque<PieceTask>,
}

impl Sched {
    pub fn reset(&mut self, epoch: u64, source: Option<Arc<dyn PageSource>>) -> Garbage {
        self.epoch = epoch;
        self.source = source;
        self.source_gen += 1;
        self.render_failures.clear();
        self.wishes.clear();
        self.rank.clear();
        self.n_visible = 0;
        self.active.clear();
        self.loading.clear();
        self.failed.clear();
        self.encoding = 0;
        self.revs.clear();
        self.refine_pending.clear();
        self.interest.clear();
        Garbage {
            _pages: std::mem::take(&mut self.pages),
            _ready: std::mem::take(&mut self.ready),
            _pieces: std::mem::take(&mut self.pieces),
        }
    }

    pub fn rev(&self, page: u32) -> u32 {
        self.revs.get(&page).copied().unwrap_or(0)
    }

    /// The same document with different content on `pages` (an edit):
    /// later loads come from `source`; the cached content of `pages` is
    /// taken out (and returned) and their revision bumped, so their tiles
    /// are stale (still drawn until redrawn from the new content) and jobs
    /// of the old content are dropped. Every other page keeps its content
    /// and its tiles. A load still running from the old source is dropped
    /// when it finishes (see `run_load`).
    pub fn replace_pages(&mut self, source: Arc<dyn PageSource>, pages: &[u32]) -> Vec<(u32, Arc<dyn PageContent>)> {
        self.source = Some(source);
        self.source_gen += 1;
        let mut out = Vec::new();
        for &p in pages {
            if let Some(c) = self.pages.remove(p) {
                out.push((p, c));
            }
            self.refine_pending.remove(&p);
            self.failed.remove(&p);
            self.render_failures.retain(|k, _| k.page() != p);
            let rev = self.rev(p) + 1;
            self.revs.insert(p, rev);
        }
        out
    }

    pub fn set_interest(&mut self, interest: Vec<u32>) {
        self.interest = interest;
    }

    /// The next draft to refine: the pending page that comes first in the
    /// UI's interest order. Pages the UI is not interested in stay pending
    /// until it is. (At most [`MAX_REFINES`] loops call this, which bounds
    /// the refines running at once, across documents.)
    fn next_refine(&mut self) -> Option<RefineJob> {
        if self.shutdown || self.refine_pending.is_empty() {
            return None;
        }
        let page = self.interest.iter().copied().find(|p| self.refine_pending.contains(p))?;
        self.refine_pending.remove(&page);
        let draft = self.pages.peek(page)?;
        Some(RefineJob { page, draft, epoch: self.epoch })
    }

    /// New wish list; the first `n_visible` entries are on screen.
    pub fn set_wishes(&mut self, wishes: Vec<Wish>, n_visible: usize) {
        self.wishes = wishes;
        self.n_visible = n_visible.min(self.wishes.len()) as u32;
        self.defer_dense_previews();
        self.rerank();
    }

    fn rerank(&mut self) {
        self.rank.clear();
        for (i, w) in self.wishes.iter().enumerate() {
            self.rank.insert(w.key, i as u32);
        }
    }

    /// Whether a finished `key` is on screen (by the current wish list).
    fn is_visible(&self, key: &JobKey) -> bool {
        self.rank.get(key).is_some_and(|&r| r < self.n_visible)
    }

    /// Whether everything wished for has been handed to the UI (or cannot
    /// be: failed pages).
    fn all_delivered(&self) -> bool {
        self.wishes
            .iter()
            .all(|w| self.failed.contains(&w.key.page()) || self.active.get(&w.key) == Some(&Stage::Sent))
    }

    /// Whether the UI should be woken for a result for `key` just handed to
    /// it: when it is on screen, or when it was the last outstanding one
    /// (the UI's pending count drops to zero, and everything delivered
    /// meanwhile without a wake is picked up). A result of a prefetch job
    /// that becomes visible later is ingested by the `prepare` of the frame
    /// that scrolls it into view.
    fn wants_wake(&self, key: &JobKey) -> bool {
        let w = self.is_visible(key) || self.all_delivered();
        if !w && log::log_enabled!(log::Level::Trace) {
            let out: Vec<_> = self
                .wishes
                .iter()
                .filter(|w| !self.failed.contains(&w.key.page()) && self.active.get(&w.key) != Some(&Stage::Sent))
                .take(3)
                .map(|w| (w.key, self.active.get(&w.key).copied()))
                .collect();
            log::trace!("no wake for {key:?}; outstanding e.g. {out:?}");
        }
        w
    }

    /// Schedule the visible exact tiles of a dense page before its preview
    /// when they cover only a small part of the page: the preview's cost
    /// grows with the whole page, theirs with the part on screen (estimate:
    /// the page's item count times the covered fraction). Pages that are not
    /// loaded yet, or light, keep the preview first (cheap and useful).
    fn defer_dense_previews(&mut self) {
        let nv = self.n_visible as usize;
        if nv < 2 {
            return;
        }
        let mut deferred: Vec<usize> = Vec::new();
        for i in 0..nv {
            let JobKey::Preview { page, .. } = self.wishes[i].key else { continue };
            let Some(content) = self.pages.peek_ref(page) else { continue };
            if content.item_count() < DENSE_ITEMS {
                continue;
            }
            let mut frac = 0.0;
            let mut tiles = 0;
            for w in &self.wishes[..nv] {
                if let JobKey::Tile(t) = w.key {
                    if t.page == page {
                        frac += w.spec.page_fraction();
                        tiles += 1;
                    }
                }
            }
            if tiles > 0 && frac <= PREVIEW_LAST_FRACTION {
                deferred.push(i);
            }
        }
        if deferred.is_empty() {
            return;
        }
        let mut moved = Vec::with_capacity(deferred.len());
        for &i in deferred.iter().rev() {
            moved.push(self.wishes.remove(i));
        }
        moved.reverse();
        let at = nv - moved.len();
        self.wishes.splice(at..at, moved);
    }

    /// Rank of the job a piece belongs to, `None` if it is no longer wanted.
    fn piece_rank(&self, t: &PieceTask) -> Option<u32> {
        let j = &t.job;
        if j.epoch != self.epoch || self.rev(j.wish.key.page()) != j.rev {
            return None;
        }
        self.rank.get(&j.wish.key).copied()
    }

    fn take_task(&mut self, max_ahead: usize) -> Option<Task> {
        if self.shutdown {
            return None;
        }
        // Best queued piece of a split job (outdated ones first: free).
        let mut best_piece: Option<(usize, u64)> = None;
        for (i, t) in self.pieces.iter().enumerate() {
            let r = self.piece_rank(t).map_or(0, |r| r as u64 + 1);
            if best_piece.is_none_or(|(_, br)| r < br) {
                best_piece = Some((i, r));
            }
        }
        let source = self.source.clone();
        let ahead = self.ready.len() + self.encoding;
        let mut found = None;
        if let Some(source) = &source {
            for (i, w) in self.wishes.iter().enumerate() {
                if best_piece.is_some_and(|(_, pr)| pr <= i as u64 + 1) {
                    break; // the piece comes first
                }
                if self.active.contains_key(&w.key) {
                    continue;
                }
                let page = w.key.page();
                if self.failed.contains(&page) {
                    continue;
                }
                if self.pages.contains(page) {
                    if ahead >= max_ahead {
                        continue; // keep looking for page loads further down
                    }
                    found = Some((*w, true, source.clone()));
                    break;
                } else if !self.loading.contains(&page) {
                    found = Some((*w, false, source.clone()));
                    break;
                }
            }
        }
        let Some((wish, loaded, source)) = found else {
            let (i, r) = best_piece?;
            let task = self.pieces.remove(i).unwrap();
            return Some(Task::Piece { task, skip: r == 0 });
        };
        let page = wish.key.page();
        if loaded {
            let content = self.pages.get(page).unwrap();
            self.active.insert(wish.key, Stage::Encoding);
            self.encoding += 1;
            Some(Task::Encode { wish, content, epoch: self.epoch, rev: self.rev(page) })
        } else {
            self.loading.insert(page);
            Some(Task::Load { page, source, epoch: self.epoch, gen: self.source_gen })
        }
    }

    /// A GPU render of `key` did not complete. Returns whether its page is
    /// now marked failed (too many attempts); otherwise the key is takeable
    /// again (encoded and rendered anew while still wished).
    fn render_failed(&mut self, key: JobKey) -> bool {
        self.active.remove(&key);
        let n = self.render_failures.entry(key).or_insert(0);
        *n += 1;
        if *n >= MAX_RENDER_ATTEMPTS {
            self.render_failures.remove(&key);
            self.failed.insert(key.page());
            true
        } else {
            false
        }
    }
}

/// GPU render attempts of one tile or preview before its page is marked
/// failed (a render error that repeats is not transient).
pub(crate) const MAX_RENDER_ATTEMPTS: u32 = 3;

enum Task {
    Load { page: u32, source: Arc<dyn PageSource>, epoch: u64, gen: u64 },
    Encode { wish: Wish, content: Arc<dyn PageContent>, epoch: u64, rev: u32 },
    /// One piece of a split job; `skip` if the job is no longer wanted.
    Piece { task: PieceTask, skip: bool },
}

/// Cumulative counters of the background threads.
#[derive(Debug, Clone, Copy, Default)]
pub struct RasterStats {
    /// Exact-scale tiles rasterized.
    pub tiles: u64,
    /// Whole-page previews rasterized.
    pub previews: u64,
    /// GPU jobs: batches of Vello renders waited for together (a heavy tile
    /// is split into pieces and spread over several jobs).
    pub gpu_jobs: u64,
    /// Vello renders (pieces) in total.
    pub pieces: u64,
    /// Sum / maximum of the per-submission GPU time (submit → done), ms.
    pub gpu_ms_total: f64,
    pub gpu_ms_max: f32,
    /// 99th percentile of the per-submission GPU time, ms (0.1 ms buckets).
    pub gpu_ms_p99: f32,
    /// Longest CPU time of one `render_to_texture` call on the raster thread
    /// (encoding resolve, uploads and `Queue::submit`), ms.
    pub submit_ms_max: f32,
    /// Maximum total GPU time of one tile (all its pieces), ms.
    pub tile_ms_max: f32,
    /// `PageSource::load_page` calls completed.
    pub page_loads: u64,
    /// Tile scenes encoded, and total CPU time spent encoding them, ms.
    pub encodes: u64,
    pub encode_ms_total: f64,
    /// Encoded scenes dropped because they were no longer wished for.
    pub dropped: u64,
    /// Highest VRAM held by tile/preview/scratch textures, bytes.
    pub peak_vram_bytes: u64,
    /// `PageContent::refine` calls completed (whatever their outcome).
    pub refines: u64,
    /// Tiles and previews without any content: no texture, no GPU work
    /// (drawn as paper). Not counted in `tiles` / `previews`.
    pub blank: u64,
    /// Blank pieces of split tiles that were skipped.
    pub blank_pieces: u64,
    /// Textures created over the VRAM budget because the UI could not make
    /// room in time (everything cached was on screen).
    pub over_budget: u64,
    /// GPU renders that did not complete (Vello error, GPU timeout, device
    /// lost); their tiles were not delivered.
    pub render_failures: u64,
}

pub(crate) struct Shared {
    pub sched: Mutex<Sched>,
    /// Signals the raster thread: new ready job, budget freed, shutdown.
    pub raster_cv: Condvar,
    /// Signals the pumps: wishes changed, room in the ready queue, shutdown.
    pub work_cv: Condvar,
    /// Signals the refine loops: a draft to refine, interest changed, shutdown.
    pub refine_cv: Condvar,
    /// Mirror of `Sched::refine_pending.len()`, readable without the lock.
    pub refine_pending_n: AtomicUsize,
    pub pool: Mutex<TexPool>,
    /// Mirror of `TexPool::free_bytes`, readable without the lock.
    pub pool_free: AtomicU64,
    pub vram: Arc<AtomicU64>,
    /// Bytes of the raster thread's scratch targets (not in `vram`).
    pub scratch_vram: Arc<AtomicU64>,
    pub vram_peak: Arc<AtomicU64>,
    /// Why the raster thread cannot render at all (its Vello renderer could
    /// not be created); `None` while it can.
    pub fatal: Mutex<Option<String>>,
    /// Bytes the raster thread is waiting to allocate (0 = not waiting).
    pub raster_need: AtomicU64,
    pub page_cache_bytes: AtomicU64,
    pub mapped_cache_bytes: AtomicU64,
    pub last_tile_ms: AtomicU32,
    /// Cost model: GPU milliseconds per path segment (f32 bits), learned
    /// from measured jobs.
    pub cost: AtomicU32,
    /// Cost model: extra GPU milliseconds per segment per unit of density.
    pub cost_dense: AtomicU32,
    pub failed_gen: AtomicU64,
    pub stats: Mutex<RasterStats>,
    /// Histogram of GPU job durations in 0.1 ms buckets (last = overflow).
    pub job_hist: Mutex<Vec<u32>>,
    pub workers: usize,
    pub vram_budget: u64,
    pub page_budget: PageBudget,
    pub max_ahead: usize,
    /// UI mirror of revisions and draft pages; lock order: `sched`, then
    /// `content`.
    pub content: Mutex<ContentView>,
    pub content_gen: AtomicU64,
    /// Asks the UI thread for a frame.
    pub wake: Arc<dyn Fn() + Send + Sync>,
    /// Finished textures (and blank results) to the UI thread.
    pub done_tx: Sender<Done>,
    /// Preview readback: what to capture (`None`: nothing).
    pub capture: Mutex<Option<CaptureSpec>>,
    /// Queue of the GPU helper thread (`None` after shutdown).
    pub helper_tx: Mutex<Option<Sender<HelperMsg>>>,
    /// Colour of the paper (RGBA8, `u32::from_be_bytes`): what blank parts
    /// of tiles and previews are cleared to (`Engine::set_paper`).
    pub paper: AtomicU32,
    /// Whether the raster thread has its Vello renderer (`RendererWish`).
    pub renderer_alive: AtomicBool,
}

impl Shared {
    pub fn new(
        workers: usize,
        vram_budget: u64,
        page_budget: PageBudget,
        wake: Arc<dyn Fn() + Send + Sync>,
        done_tx: Sender<Done>,
    ) -> Self {
        Self {
            content: Mutex::new(ContentView::default()),
            content_gen: AtomicU64::new(0),
            wake,
            sched: Mutex::new(Sched::default()),
            raster_cv: Condvar::new(),
            work_cv: Condvar::new(),
            refine_cv: Condvar::new(),
            refine_pending_n: AtomicUsize::new(0),
            pool: Mutex::new(TexPool::default()),
            pool_free: AtomicU64::new(0),
            vram: Arc::new(AtomicU64::new(0)),
            scratch_vram: Arc::new(AtomicU64::new(0)),
            vram_peak: Arc::new(AtomicU64::new(0)),
            fatal: Mutex::new(None),
            raster_need: AtomicU64::new(0),
            page_cache_bytes: AtomicU64::new(0),
            mapped_cache_bytes: AtomicU64::new(0),
            last_tile_ms: AtomicU32::new(0),
            cost: AtomicU32::new(COST_START.to_bits()),
            cost_dense: AtomicU32::new((COST_START / DENSITY_K).to_bits()),
            failed_gen: AtomicU64::new(0),
            stats: Mutex::new(RasterStats::default()),
            job_hist: Mutex::new(vec![0; 1001]),
            workers,
            vram_budget,
            page_budget,
            max_ahead: (workers * 2).clamp(4, 24),
            done_tx,
            capture: Mutex::new(None),
            helper_tx: Mutex::new(None),
            paper: AtomicU32::new(u32::MAX),
            renderer_alive: AtomicBool::new(false),
        }
    }

    /// Idle trim of the page cache (see [`PageCache::shrink`]): the bytes
    /// given back. The pages load again when a tile needs them.
    pub fn trim_pages(&self, ram: u64, center: f64, near: f64) -> u64 {
        let out = {
            let mut s = self.sched.lock();
            let before = s.pages.bytes;
            let out = s.pages.shrink(ram, center, near);
            if out.is_empty() {
                return 0;
            }
            for (p, _) in &out {
                s.refine_pending.remove(p);
            }
            self.refine_pending_n.store(s.refine_pending.len(), Ordering::Relaxed);
            self.publish_page_bytes(&s);
            self.publish_content(|v| {
                for (p, _) in &out {
                    v.drafts.remove(p);
                }
            });
            (before - s.pages.bytes, out)
        };
        // Freeing hundreds of megabytes takes a while: not on this thread.
        let (freed, pages) = out;
        std::thread::spawn(move || drop(pages));
        freed
    }

    /// Store the page cache sizes for the UI. Call with the scheduler lock held.
    fn publish_page_bytes(&self, s: &Sched) {
        self.page_cache_bytes.store(s.pages.bytes, Ordering::Relaxed);
        self.mapped_cache_bytes.store(s.pages.mapped, Ordering::Relaxed);
    }

    /// Wake the work loops for `n` new tasks.
    fn notify_work(&self, n: usize) {
        if n >= self.workers {
            self.work_cv.notify_all();
        } else {
            for _ in 0..n {
                self.work_cv.notify_one();
            }
        }
    }
}

#[cfg(windows)]
extern "system" {
    fn GetCurrentThread() -> isize;
    fn SetThreadPriority(thread: isize, priority: i32) -> i32;
}

/// Run the calling thread below normal priority so CPU-bound page loading
/// and encoding never preempt the UI thread (or a thread holding a lock the
/// UI thread may want). No engine thread ever runs above normal priority.
pub(crate) fn lower_thread_priority() {
    #[cfg(windows)]
    // SAFETY: plain Win32 calls on the current thread's pseudo handle.
    unsafe {
        const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// Run the calling thread at the lowest normal-class priority: background
/// refinement only takes CPU time the pumps (below normal) and the UI leave
/// idle, so its threads never compete with what is on screen.
pub(crate) fn lowest_thread_priority() {
    #[cfg(windows)]
    // SAFETY: as in `lower_thread_priority`.
    unsafe {
        const THREAD_PRIORITY_LOWEST: i32 = -2;
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
}

/// Thread counts of the engine's two rayon pools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PoolSizes {
    /// `workers` pump loops plus idle helpers for the inner parallelism of
    /// page content (e.g. an image's mip pyramid built while encoding).
    pub work: usize,
    /// [`MAX_REFINES`] refine loops plus helpers for the refines' inner
    /// parallelism (and for dropping large garbage).
    pub refine: usize,
}

/// Pool sizes for `workers` pumps on a machine with `cores` hardware
/// threads; `helpers` overrides the work pool's helper count
/// (`PDFRUST_HELPERS`, measurement only).
///
/// Earlier both pools had a helper per pump (3·workers + 2 threads, 46 on 16
/// cores, on top of the scene crate's pools). Now the work pool gets a
/// quarter helper per pump (at least 2: a pump blocked in a lazy initializer
/// still finds help) and the refine pool half the cores. Every thread runs
/// below normal priority, the refine pool at the lowest, so even when all
/// are runnable they only use what the UI and the raster thread leave idle.
pub(crate) fn pool_sizes(cores: usize, workers: usize, helpers: Option<usize>) -> PoolSizes {
    let cores = cores.max(1);
    let workers = workers.max(1);
    let work_helpers = helpers.unwrap_or((workers / 4).max(2));
    PoolSizes { work: workers + work_helpers, refine: MAX_REFINES + (cores / 2).max(2) }
}

/// GPU cost model of one Vello render, learned from measured jobs:
/// `ms ≈ PIECE_OVERHEAD_MS + r · segs + q · segs · density` with
/// `density = segs / pixels` (dense content costs more per segment).
#[derive(Clone, Copy)]
pub(crate) struct CostModel {
    /// Milliseconds per path segment.
    r: f32,
    /// Additional milliseconds per segment and unit of density.
    q: f32,
}

impl CostModel {
    /// `segs · density` of a piece.
    fn dense_term(segs: u32, px: u64) -> f32 {
        segs as f32 * (segs as f32 / px.max(1) as f32).min(DENSITY_CAP)
    }

    fn estimate_ms(&self, segs: u32, px: u64) -> f32 {
        PIECE_OVERHEAD_MS + self.r * segs as f32 + self.q * Self::dense_term(segs, px)
    }

    /// Whether a piece must be split to stay within the job target and
    /// Vello's buffer limits.
    fn too_big(&self, segs: u32, px: u64) -> bool {
        segs as f32 > SEG_BUDGET_MIN && (self.estimate_ms(segs, px) > TARGET_JOB_MS || segs as f32 > SEG_BUDGET_MAX)
    }
}

impl Shared {
    fn cost_model(&self) -> CostModel {
        CostModel {
            r: f32::from_bits(self.cost.load(Ordering::Relaxed)),
            q: f32::from_bits(self.cost_dense.load(Ordering::Relaxed)),
        }
    }

    /// Update the UI mirror. Call with the scheduler lock held.
    pub(crate) fn publish_content(&self, f: impl FnOnce(&mut ContentView)) {
        let mut v = self.content.lock();
        f(&mut v);
        self.content_gen.fetch_add(1, Ordering::AcqRel);
    }
}

/// Tell the persistent worker loops that the wish list (or the room in the
/// ready queue, or the refine order) changed. Never takes the scheduler lock.
/// The refine loops are only woken when a draft is waiting for them.
pub(crate) fn kick(shared: &Shared) {
    shared.work_cv.notify_all();
    if shared.refine_pending_n.load(Ordering::Relaxed) > 0 {
        shared.refine_cv.notify_all();
    }
}

/// Start the persistent loops: `shared.workers` pumps on the work pool and
/// [`MAX_REFINES`] refine loops on the refine pool. They run until shutdown.
///
/// The loops never return while the engine lives, so no pool ever has a
/// *queued* pump or refine job. That matters because page content may use
/// rayon internally (mip pyramids, resampling, decoding) inside a lazy
/// initializer such as `OnceLock::get_or_init`: a worker blocked in such a
/// `join` steals queued jobs of its pool, and a stolen pump encoding the same
/// page would re-enter that initializer on the same thread and deadlock.
/// With only leaf jobs to steal, that cannot happen. For the same reason the
/// pieces of a split tile are not rayon jobs: they wait in the scheduler's
/// own queue ([`Sched::pieces`]) and only the pump loops take them.
///
/// Loops are queued jobs too until a thread has taken them, so none does any
/// work before all of its pool have one ([`spawn_loops`]). A pump that loaded
/// a page earlier and waited in it for an image to be decoded stole one of
/// the loops still queued, and the page never finished loading.
pub(crate) fn start_loops(shared: &Arc<Shared>, pools: &Pools) {
    let sh = shared.clone();
    spawn_loops(&pools.work, shared.workers, move || pump(&sh));
    let sh = shared.clone();
    spawn_loops(&pools.refine, MAX_REFINES, move || refine_loop(&sh));
}

/// Run `body` `n` times on `pool` (which has at least `n` threads and nothing
/// else to do), each on a thread of its own, all from the moment the last of
/// them has its thread.
fn spawn_loops(pool: &rayon::ThreadPool, n: usize, body: impl Fn() + Send + Sync + 'static) {
    debug_assert!(pool.current_num_threads() >= n, "{n} loops need a thread each");
    let shared = Arc::new((std::sync::Barrier::new(n), body));
    for _ in 0..n {
        let shared = shared.clone();
        pool.spawn(move || {
            // (Blocks the thread: a waiting one steals no other loop.)
            shared.0.wait();
            (shared.1)();
        });
    }
}

fn refine_loop(shared: &Shared) {
    loop {
        diag::set(St::RefineWait);
        let job = {
            let mut s = shared.sched.lock();
            loop {
                if s.shutdown {
                    diag::set(St::PumpExit);
                    return;
                }
                if let Some(j) = s.next_refine() {
                    shared.refine_pending_n.store(s.refine_pending.len(), Ordering::Relaxed);
                    break j;
                }
                shared.refine_cv.wait(&mut s);
            }
        };
        diag::set(St::Refine);
        run_refine(shared, job);
    }
}

/// Refine one draft (on the refine pool, outside every lock) and swap the
/// result into the page cache if the page still holds that draft.
fn run_refine(shared: &Shared, job: RefineJob) {
    let t0 = Instant::now();
    let res = catch_unwind(AssertUnwindSafe(|| job.draft.refine()));
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let page = job.page;
    let mut garbage: Vec<Arc<dyn PageContent>> = Vec::new();
    let mut panic_payload = None;
    let shutdown;
    {
        let mut s = shared.sched.lock();
        shared.stats.lock().refines += 1;
        shutdown = s.shutdown;
        let current = s.epoch == job.epoch && !s.shutdown && s.pages.holds(page, &job.draft);
        match res {
            Ok(Some(full)) if current => {
                // A refined page can be a draft again (an intermediate stage,
                // e.g. low-resolution images): it is shown and refined once
                // more.
                let still_draft = full.is_draft();
                let ev = s.pages.insert(page, full, shared.page_budget);
                for (p, _) in &ev.pages {
                    s.refine_pending.remove(p);
                }
                if still_draft {
                    s.refine_pending.insert(page);
                    shared.refine_cv.notify_all();
                }
                shared.refine_pending_n.store(s.refine_pending.len(), Ordering::Relaxed);
                let rev = s.rev(page) + 1;
                s.revs.insert(page, rev);
                shared.publish_page_bytes(&s);
                shared.publish_content(|v| {
                    v.revs.insert(page, rev);
                    if !still_draft {
                        v.drafts.remove(&page);
                    }
                    for (p, _) in &ev.pages {
                        v.drafts.remove(p);
                    }
                });
                log::info!("page {page}: draft refined in {ms:.0} ms");
                // Queued jobs of the draft are outdated now (dropped by the
                // raster thread); the UI re-wishes their keys on `wake`.
                shared.raster_cv.notify_all();
                shared.work_cv.notify_all();
                garbage.extend(ev.pages.into_iter().map(|(_, c)| c));
                garbage.extend(ev.replaced);
            }
            Ok(Some(full)) => {
                // Evicted, replaced or another document meanwhile.
                log::debug!("page {page}: refined content no longer needed ({ms:.0} ms)");
                garbage.push(full);
            }
            other => {
                // `None` or a panic: the draft stays as the final content
                // (never retried; the page is not marked failed).
                if let Err(p) = other {
                    log::error!("page {page}: refine panicked after {ms:.0} ms; the draft is final");
                    panic_payload = Some(p);
                } else {
                    log::info!("page {page}: refine gave up after {ms:.0} ms; the draft is final");
                }
                if current {
                    shared.publish_content(|v| {
                        v.drafts.remove(&page);
                    });
                }
            }
        }
    }
    // Possibly gigabytes: freed here, on the refine thread.
    drop(job);
    drop(garbage);
    drop(panic_payload);
    // A refine may outlive `Engine::drop` (waited for only briefly): no
    // wake for an engine that is gone.
    if !shutdown {
        (shared.wake)();
    }
}

fn pump(shared: &Shared) {
    loop {
        diag::set(St::PumpLock);
        let task = {
            let mut s = shared.sched.lock();
            loop {
                if s.shutdown {
                    diag::set(St::PumpExit);
                    return;
                }
                if let Some(t) = s.take_task(shared.max_ahead) {
                    break t;
                }
                diag::set(St::PumpWait);
                shared.work_cv.wait(&mut s);
                diag::set(St::PumpLock);
            }
        };
        match task {
            Task::Load { page, source, epoch, gen } => {
                diag::set(St::Load);
                run_load(shared, page, source, epoch, gen)
            }
            Task::Encode { wish, content, epoch, rev } => {
                diag::set(St::Encode);
                run_encode(shared, wish, content, epoch, rev)
            }
            Task::Piece { task, skip } => {
                diag::set(St::Piece);
                run_piece(shared, task, skip)
            }
        }
    }
}

fn run_load(shared: &Shared, page: u32, source: Arc<dyn PageSource>, epoch: u64, gen: u64) {
    let res = catch_unwind(AssertUnwindSafe(|| source.load_page(page as usize)));
    // Possibly the last reference to a replaced source: dropped outside the
    // lock. Its identity is `gen`, not its address (which a new source may
    // get once this one is freed).
    drop(source);
    let draft = matches!(&res, Ok(Ok(c)) if c.is_draft());
    let mut garbage = Evicted::default();
    let mut failed = false;
    {
        let mut s = shared.sched.lock();
        if s.epoch != epoch {
            return;
        }
        s.loading.remove(&page);
        // Loaded from a source an edit replaced (`Sched::replace_pages`):
        // load it again from the current one.
        if s.source_gen != gen {
            drop(s);
            drop(res);
            shared.work_cv.notify_all();
            (shared.wake)();
            return;
        }
        match res {
            Ok(Ok(content)) => {
                garbage = s.pages.insert(page, content, shared.page_budget);
                for (p, _) in &garbage.pages {
                    s.refine_pending.remove(p);
                }
                if draft {
                    s.refine_pending.insert(page);
                } else {
                    s.refine_pending.remove(&page);
                }
                shared.refine_pending_n.store(s.refine_pending.len(), Ordering::Relaxed);
                shared.publish_content(|v| {
                    for (p, _) in &garbage.pages {
                        v.drafts.remove(p);
                    }
                    if draft {
                        v.drafts.insert(page);
                    } else {
                        v.drafts.remove(&page);
                    }
                });
                shared.publish_page_bytes(&s);
                shared.stats.lock().page_loads += 1;
                // The page's item count is known now: its preview may have
                // to wait for its visible tiles.
                let visible_preview = s.wishes[..s.n_visible as usize]
                    .iter()
                    .any(|w| matches!(w.key, JobKey::Preview { page: p, .. } if p == page));
                if visible_preview {
                    s.defer_dense_previews();
                    s.rerank();
                }
                if draft {
                    shared.refine_cv.notify_all();
                }
                // Tasks of this page are takeable now.
                shared.work_cv.notify_all();
            }
            Ok(Err(e)) => {
                log::warn!("page {page}: {e}");
                s.failed.insert(page);
                shared.failed_gen.fetch_add(1, Ordering::Relaxed);
                failed = true;
            }
            Err(_) => {
                log::error!("page {page}: load_page panicked");
                s.failed.insert(page);
                shared.failed_gen.fetch_add(1, Ordering::Relaxed);
                failed = true;
            }
        }
    }
    drop(garbage);
    if failed {
        // The UI shows failed pages differently and stops counting their
        // wishes as pending: it needs a frame to learn about it.
        (shared.wake)();
    }
}

/// Result of encoding one tile or preview.
#[derive(Default)]
struct EncodeOut {
    pieces: Vec<Piece>,
    /// Some blank pieces were skipped (the texture must be cleared).
    skipped: u32,
}

fn run_encode(shared: &Shared, wish: Wish, content: Arc<dyn PageContent>, epoch: u64, rev: u32) {
    let t0 = Instant::now();
    let cost = shared.cost_model();
    let mut prof = EncodeProfile::default();
    let res = catch_unwind(AssertUnwindSafe(|| plan_encode(&*content, &wish.spec, cost, &mut prof)));
    match res {
        Ok(Planned::Done(out)) => {
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            log_encode(&wish.spec, &prof, &out.pieces, ms, 1);
            drop(content);
            let mut s = shared.sched.lock();
            complete_encode(shared, &mut s, wish, epoch, rev, Ok(out), ms);
        }
        Ok(Planned::Split(leaves)) => {
            let n = leaves.len() as u32;
            let job = Arc::new(SplitJob {
                wish,
                epoch,
                rev,
                content,
                cost,
                t0,
                state: Mutex::new(SplitState {
                    left: n,
                    cpu_ms: t0.elapsed().as_secs_f64() * 1e3,
                    prof,
                    ..Default::default()
                }),
            });
            let mut s = shared.sched.lock();
            if s.epoch != epoch {
                return;
            }
            for (idx, rect) in leaves.into_iter().enumerate() {
                s.pieces.push_back(PieceTask { job: job.clone(), idx: idx as u32, rect });
            }
            drop(s);
            // This pump takes one of them itself on its next turn.
            shared.notify_work(n.saturating_sub(1) as usize);
        }
        Err(_) => {
            drop(content);
            let mut s = shared.sched.lock();
            complete_encode(shared, &mut s, wish, epoch, rev, Err(()), 0.0);
        }
    }
}

/// Encode one planned piece of a split job; the last one completes the job.
fn run_piece(shared: &Shared, task: PieceTask, skip: bool) {
    let job = task.job;
    let mut out = EncodeOut::default();
    let mut prof = EncodeProfile::default();
    let mut failed = false;
    let t = Instant::now();
    if !skip && !job.state.lock().abandoned {
        let res = catch_unwind(AssertUnwindSafe(|| {
            encode_rec(&*job.content, &job.wish.spec, job.cost, task.rect, None, &mut out, &mut prof)
        }));
        failed = res.is_err();
    }
    let ms = t.elapsed().as_secs_f64() * 1e3;
    let finished = {
        let mut st = job.state.lock();
        st.left -= 1;
        st.failed |= failed;
        st.abandoned |= skip;
        st.cpu_ms += ms;
        st.prof.add(&prof);
        if !out.pieces.is_empty() {
            st.done.push((task.idx, std::mem::take(&mut out.pieces)));
        }
        st.left == 0
    };
    if !finished {
        return;
    }
    if job.state.lock().abandoned {
        // Some pieces were never encoded: the result is incomplete even if
        // the key is wished again meanwhile.
        let mut s = shared.sched.lock();
        if s.epoch == job.epoch {
            s.encoding -= 1;
            s.active.remove(&job.wish.key);
            shared.stats.lock().dropped += 1;
            drop(s);
            let done = std::mem::take(&mut job.state.lock().done);
            for p in done.into_iter().flat_map(|(_, p)| p) {
                drop(p.scene);
            }
            shared.work_cv.notify_one();
        }
        return;
    }
    let (res, cpu_ms) = {
        let mut st = job.state.lock();
        let mut done = std::mem::take(&mut st.done);
        done.sort_by_key(|(i, _)| *i);
        let pieces: Vec<Piece> = done.into_iter().flat_map(|(_, p)| p).collect();
        let res = if st.failed {
            Err(())
        } else {
            Ok(EncodeOut { pieces, skipped: st.prof.skipped })
        };
        if let Ok(o) = &res {
            log_encode(&job.wish.spec, &st.prof, &o.pieces, job.t0.elapsed().as_secs_f64() * 1e3, 0);
        }
        (res, st.cpu_ms)
    };
    let mut s = shared.sched.lock();
    complete_encode(shared, &mut s, job.wish, job.epoch, job.rev, res, cpu_ms);
}

/// Hand an encoded tile on: to the raster thread, or straight to the UI for
/// a blank one. Called with the scheduler lock held (released inside).
fn complete_encode(
    shared: &Shared,
    s: &mut parking_lot::MutexGuard<'_, Sched>,
    wish: Wish,
    epoch: u64,
    rev: u32,
    res: Result<EncodeOut, ()>,
    ms: f64,
) {
    if s.epoch != epoch {
        return;
    }
    s.encoding -= 1;
    {
        let mut st = shared.stats.lock();
        st.encodes += 1;
        st.encode_ms_total += ms;
    }
    let fresh = s.rev(wish.key.page()) == rev;
    match res {
        Ok(out) if s.rank.contains_key(&wish.key) && !s.shutdown && fresh => {
            if out.pieces.is_empty() {
                // Nothing to draw: no texture, no GPU work.
                s.active.insert(wish.key, Stage::Sent);
                shared.stats.lock().blank += 1;
                let wake = s.wants_wake(&wish.key);
                if shared.done_tx.send(Done { epoch, rev, key: wish.key, tex: None, seeded: false }).is_ok() && wake {
                    parking_lot::MutexGuard::unlocked(s, || (shared.wake)());
                }
                // One more slot ahead, and the key's encoding slot is free.
                shared.work_cv.notify_one();
                return;
            }
            if out.skipped > 0 {
                shared.stats.lock().blank_pieces += out.skipped as u64;
            }
            s.active.insert(wish.key, Stage::Ready);
            s.ready.push(Encoded {
                epoch,
                rev,
                wish,
                pieces: out.pieces,
                tex: None,
                gpu_ms: 0.0,
                clear: out.skipped > 0,
            });
            shared.raster_cv.notify_all();
        }
        Ok(out) => {
            s.active.remove(&wish.key);
            shared.stats.lock().dropped += 1;
            parking_lot::MutexGuard::unlocked(s, || {
                for p in out.pieces {
                    drop(p.scene);
                }
            });
            shared.work_cv.notify_one();
        }
        Err(()) => {
            log::error!("page {}: encode_region panicked", wish.key.page());
            s.active.remove(&wish.key);
            s.failed.insert(wish.key.page());
            shared.failed_gen.fetch_add(1, Ordering::Relaxed);
            // Without a frame the UI would keep waiting for this page.
            parking_lot::MutexGuard::unlocked(s, || (shared.wake)());
            shared.work_cv.notify_one();
        }
    }
}

/// A GPU render of `key` did not complete (its texture was not delivered):
/// make the key takeable again, or mark its page failed after
/// [`MAX_RENDER_ATTEMPTS`]. Wakes the UI either way (it shows the failure,
/// or re-publishes its wishes).
fn fail_render(shared: &Shared, key: JobKey, epoch: u64) {
    shared.stats.lock().render_failures += 1;
    {
        let mut s = shared.sched.lock();
        if s.epoch != epoch || s.shutdown {
            return;
        }
        if s.render_failed(key) {
            log::error!("{key:?}: GPU render failed {MAX_RENDER_ATTEMPTS} times; page {} marked failed", key.page());
            shared.failed_gen.fetch_add(1, Ordering::Relaxed);
        } else {
            log::warn!("{key:?}: GPU render did not complete; it will be rendered again");
        }
    }
    shared.work_cv.notify_one();
    (shared.wake)();
}

/// How the pump proceeds with a tile after looking at its estimate.
enum Planned {
    /// Encoded right away (one piece, blank, or split by the fallback).
    Done(EncodeOut),
    /// Planned leaves to encode in parallel.
    Split(Vec<PxRect>),
}

/// Look at the whole target once and either encode it right away or plan
/// how to cut it: from one cost grid when the content provides one, else
/// (no estimate at all) from the item count on a uniform grid.
fn plan_encode(
    content: &dyn PageContent,
    spec: &RasterSpec,
    cost: CostModel,
    prof: &mut EncodeProfile,
) -> Planned {
    let (w, h) = (spec.width, spec.height);
    let root = (0, 0, w, h);
    let t = Instant::now();
    let pre = content.preflight(spec.region(0, 0, w, h), spec.transform(0, 0));
    prof.fit_calls += 1;
    prof.fit_ms += t.elapsed().as_secs_f64() * 1e3;
    let mut out = EncodeOut::default();
    match pre.segments {
        Some(0) => {
            prof.skipped += 1;
            Planned::Done(out)
        }
        Some(n) => {
            let fits = pre.fits && w <= MAX_RENDER_PX && h <= MAX_RENDER_PX;
            let heavy = cost.too_big(n.min(u32::MAX as u64) as u32, w as u64 * h as u64);
            if plan::splittable(root) && (heavy || !fits) {
                let cell = plan::grid_cell(w, h);
                let (cols, rows) = (w.div_ceil(cell), h.div_ceil(cell));
                let t = Instant::now();
                let grid = content.cost_grid(spec.grid_region(cols * cell, rows * cell), spec.transform(0, 0), cols, rows);
                prof.grid_ms += t.elapsed().as_secs_f64() * 1e3;
                if let Some(g) = grid.filter(|g| g.cols == cols && g.rows == rows) {
                    let sat = Sat::new(&g, cell, w, h);
                    let heavy = |segs: f64, px: u64| cost.too_big(segs.min(u32::MAX as f64) as u32, px);
                    let mut leaves = Vec::new();
                    plan::plan(&sat, root, &heavy, &mut leaves);
                    prof.planned = leaves.len() as u32;
                    if leaves.len() > 1 {
                        return Planned::Split(leaves);
                    }
                }
            }
            // Light enough, or no usable grid (preflight recursion), or too
            // big for Vello's buffers although light (the recursion splits
            // until it fits).
            encode_rec(content, spec, cost, root, Some(pre), &mut out, prof);
            Planned::Done(out)
        }
        None => {
            // No estimate from the content: pre-split on a uniform grid so a
            // dense page is not encoded whole just to find out that it must
            // be split (each cell is then checked and split on its own).
            let s = spec.scale;
            let area = (w as f64 / s).min(spec.page_w) * (h as f64 / s).min(spec.page_h);
            let frac = (area / (spec.page_w * spec.page_h).max(1e-9)).min(1.0);
            let est_segs = content.item_count() as f64 * frac * 5.0;
            let mut grid = 1u32;
            let slack = 2.0;
            loop {
                let g2 = (grid * grid) as f64;
                let px = (w as u64 * h as u64) / (grid * grid) as u64;
                let segs = (est_segs / g2).min(u32::MAX as f64) as u32;
                // Only pre-split when clearly needed (the estimate is rough).
                let clearly = segs as f32 > SEG_BUDGET_MIN
                    && (cost.estimate_ms(segs, px) > TARGET_JOB_MS * slack || segs as f32 > SEG_BUDGET_MAX * slack);
                if !clearly || w / (grid * 2) < MIN_PIECE || h / (grid * 2) < MIN_PIECE {
                    break;
                }
                grid *= 2;
            }
            if grid == 1 {
                encode_rec(content, spec, cost, root, Some(pre), &mut out, prof);
                return Planned::Done(out);
            }
            // Piece edges on multiples of 16 px keep Vello's internal tile
            // grid identical to that of an unsplit render.
            let cut = |len: u32, i: u32| if i == grid { len } else { (len * i / grid) / 16 * 16 };
            let xs: Vec<u32> = (0..=grid).map(|i| cut(w, i)).collect();
            let ys: Vec<u32> = (0..=grid).map(|i| cut(h, i)).collect();
            let mut leaves = Vec::new();
            for j in 0..grid as usize {
                for i in 0..grid as usize {
                    leaves.push((xs[i], ys[j], xs[i + 1], ys[j + 1]));
                }
            }
            prof.planned = leaves.len() as u32;
            Planned::Split(leaves)
        }
    }
}

fn log_encode(spec: &RasterSpec, prof: &EncodeProfile, pieces: &[Piece], ms: f64, inline: u32) {
    if !log::log_enabled!(log::Level::Debug) || (pieces.len() <= 1 && prof.skipped == 0 && ms < 5.0) {
        return;
    }
    log::debug!(
        "encode {}x{} @ {:.3}: {} pieces ({} planned{}), {:.1} ms; {} fit checks {:.1} ms, grid {:.1} ms, {} encodes {:.1} ms ({} discarded, {} blank skipped), {} segments",
        spec.width,
        spec.height,
        spec.scale,
        pieces.len(),
        prof.planned,
        if inline == 1 { ", inline" } else { ", parallel" },
        ms,
        prof.fit_calls,
        prof.fit_ms,
        prof.grid_ms,
        prof.encodes,
        prof.encode_ms,
        prof.discarded,
        prof.skipped,
        pieces.iter().map(|p| p.scene.encoding().n_path_segments as u64).sum::<u64>(),
    );
}

/// Where the time of one encode went (debug logging only).
#[derive(Default)]
struct EncodeProfile {
    fit_calls: u32,
    fit_ms: f64,
    grid_ms: f64,
    encodes: u32,
    encode_ms: f64,
    discarded: u32,
    /// Blank pieces (or a blank whole target) not encoded.
    skipped: u32,
    /// Leaves planned from the estimate (0 = not planned).
    planned: u32,
}

impl EncodeProfile {
    fn add(&mut self, o: &EncodeProfile) {
        self.fit_calls += o.fit_calls;
        self.fit_ms += o.fit_ms;
        self.grid_ms += o.grid_ms;
        self.encodes += o.encodes;
        self.encode_ms += o.encode_ms;
        self.discarded += o.discarded;
        self.skipped += o.skipped;
    }
}

/// Encode `rect` of `spec` as one piece, or halve it while the hard limits
/// (Vello's buffers, 4096 px) or the soft limit (GPU time) say so. `known`
/// is the preflight of exactly this rectangle if the caller has it. Blank
/// rectangles produce no piece (`prof.skipped`).
#[allow(clippy::too_many_arguments)]
fn encode_rec(
    content: &dyn PageContent,
    spec: &RasterSpec,
    cost: CostModel,
    r: PxRect,
    known: Option<Preflight>,
    out: &mut EncodeOut,
    prof: &mut EncodeProfile,
) {
    let (x0, y0, x1, y1) = r;
    let (w, h) = (x1 - x0, y1 - y0);
    let region = spec.region(x0, y0, x1, y1);
    let transform = spec.transform(x0, y0);
    let split = |out: &mut EncodeOut, prof: &mut EncodeProfile| {
        for half in plan::halves(r) {
            encode_rec(content, spec, cost, half, None, out, prof);
        }
    };
    let splittable = plan::splittable(r);
    // Hard limits first (checked before encoding, so nothing is wasted):
    // Vello renders a scene that overflows its fixed-size buffers blank, and
    // does not render targets above ~4096 px (vello#680).
    let pre = match known {
        Some(p) => p,
        None => {
            let t = Instant::now();
            let p = content.preflight(region, transform);
            prof.fit_calls += 1;
            prof.fit_ms += t.elapsed().as_secs_f64() * 1e3;
            p
        }
    };
    if pre.segments == Some(0) {
        // Nothing in here: the texture stays paper white.
        out.skipped += 1;
        prof.skipped += 1;
        return;
    }
    let fits = w <= MAX_RENDER_PX && h <= MAX_RENDER_PX && pre.fits;
    // Soft limit, from the estimate: split before encoding anything.
    let heavy = pre.segments.is_some_and(|n| cost.too_big(n.min(u32::MAX as u64) as u32, w as u64 * h as u64));
    if splittable && (!fits || heavy) {
        split(out, prof);
        return;
    }
    let t = Instant::now();
    let mut scene = Scene::new();
    content.encode_region(&mut scene, region, transform);
    prof.encodes += 1;
    prof.encode_ms += t.elapsed().as_secs_f64() * 1e3;
    let segs = scene.encoding().n_path_segments;
    // Soft limit on the real scene (the estimate can be low): keep each
    // GPU job short.
    if splittable && cost.too_big(segs, w as u64 * h as u64) {
        drop(scene);
        prof.discarded += 1;
        split(out, prof);
    } else {
        if !splittable && !fits {
            log::warn!("{w}x{h} px piece still exceeds Vello's limits; it may render incompletely");
        }
        out.pieces.push(Piece { scene, x: x0, y: y0, w, h, small: pre.small });
    }
}

/// Message from the background threads to the UI thread.
pub(crate) struct Done {
    pub epoch: u64,
    /// Content revision of the page this texture was rasterized from.
    pub rev: u32,
    pub key: JobKey,
    /// `None`: the tile or preview has no content (paper only).
    pub tex: Option<Tex>,
    /// A preview uploaded from stored pixels (`Engine::seed_preview`), not
    /// rasterized from the page: shown like stale content until replaced.
    pub seeded: bool,
}

pub(crate) struct RasterCtx {
    pub shared: Arc<Shared>,
    pub gpu: Gpu,
    pub wake: Arc<dyn Fn() + Send + Sync>,
    pub factory: TexFactory,
    pub pipeline_cache: Option<crate::pipeline_cache::PersistentCache>,
}

/// Render targets for pieces of split tiles, used round robin. A target can
/// be larger than the piece rendered into it (Vello only writes the piece's
/// area); copies into the tile textures are recorded into one encoder and
/// submitted when a slot is about to be reused or the batch ends.
///
/// The targets live in their own VRAM counter (`Shared::scratch_vram`), not
/// in `vram_budget`: counted there they could take the room the visible
/// tiles need, which the UI can never evict (a livelock). They are bounded
/// by `cap` instead and released after [`SCRATCH_IDLE`] without work.
struct Scratch {
    slots: Vec<Option<Tex>>,
    /// Slots written since the last copy submission.
    dirty: Vec<bool>,
    next: usize,
    copies: Option<wgpu::CommandEncoder>,
    copy_submits: u64,
    copies_recorded: u64,
    /// Most bytes all slots together may hold (one slot may exceed it).
    cap: u64,
}

/// The raster thread releases its scratch targets after this long without
/// a job.
const SCRATCH_IDLE: Duration = Duration::from_secs(2);

/// Bytes the scratch targets may hold for a VRAM budget of `vram_budget`:
/// an eighth of it, at least one full-size target.
fn scratch_cap(vram_budget: u64) -> u64 {
    let full = MAX_RENDER_PX as u64 * MAX_RENDER_PX as u64 * 4;
    (vram_budget / 8).max(full)
}

/// Size of a new scratch target for a `w × h` piece, given the slot's old
/// size `(cw, ch)` (0 if empty): grown in steps of 256 px, at most
/// `MAX_RENDER_PX` (unless the piece itself is larger) and the device limit.
fn scratch_size(cw: u32, ch: u32, w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    let nw = cw.max(w.next_multiple_of(256)).min(MAX_RENDER_PX.max(w));
    let nh = ch.max(h.next_multiple_of(256)).min(MAX_RENDER_PX.max(h));
    clamp_dims(nw, nh, max_dim)
}

impl Scratch {
    fn new(cap: u64) -> Self {
        Self {
            slots: (0..SCRATCH_SLOTS).map(|_| None).collect(),
            dirty: vec![false; SCRATCH_SLOTS],
            next: 0,
            copies: None,
            copy_submits: 0,
            copies_recorded: 0,
            cap,
        }
    }

    /// Whether any target is allocated.
    fn held(&self) -> bool {
        self.slots.iter().any(Option::is_some)
    }

    /// Submit pending copies and free every target.
    fn release(&mut self, gpu: &Gpu) {
        self.flush(gpu);
        let n = self.slots.iter_mut().filter_map(Option::take).count();
        if n > 0 {
            log::debug!("released {n} idle scratch targets");
        }
    }

    /// Submit the recorded copies (and clears), if any.
    fn flush(&mut self, gpu: &Gpu) {
        if let Some(enc) = self.copies.take() {
            diag::set(St::RasterFlush);
            gpu.queue.submit([enc.finish()]);
            self.copy_submits += 1;
        }
        self.dirty.iter_mut().for_each(|d| *d = false);
    }

    fn encoder(&mut self, gpu: &Gpu) -> &mut wgpu::CommandEncoder {
        self.copies.get_or_insert_with(|| {
            gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pdfrust pieces") })
        })
    }

    /// A slot able to hold a `w × h` render whose previous content has been
    /// copied out (the pending copies are submitted first if needed).
    fn slot(&mut self, ctx: &RasterCtx, w: u32, h: u32) -> usize {
        let i = self.next;
        self.next = (self.next + 1) % self.slots.len();
        if self.dirty[i] {
            self.flush(&ctx.gpu);
        }
        let fits = self.slots[i].as_ref().is_some_and(|t| t.width >= w && t.height >= h);
        if !fits {
            let (cw, ch) = self.slots[i].as_ref().map_or((0, 0), |t| (t.width, t.height));
            let (nw, nh) = scratch_size(cw, ch, w, h, ctx.factory.max_dim);
            // Drop the old target first, then make room under the cap: once
            // the pending copies are submitted every other slot is free.
            self.slots[i] = None;
            let others: u64 = self.slots.iter().flatten().map(Tex::bytes).sum();
            if others + nw as u64 * nh as u64 * 4 > self.cap {
                self.flush(&ctx.gpu);
                self.slots.iter_mut().for_each(|s| *s = None);
            }
            self.slots[i] = Some(ctx.factory.create_scratch(nw, nh));
        }
        i
    }

    /// Record clearing `tex` to the paper colour (white unless
    /// `Engine::set_paper` says otherwise).
    fn clear_white(&mut self, gpu: &Gpu, tex: &Tex, paper: [u8; 4]) {
        let c = |v: u8| v as f64 / 255.0;
        let clear = wgpu::Color { r: c(paper[0]), g: c(paper[1]), b: c(paper[2]), a: c(paper[3]) };
        let enc = self.encoder(gpu);
        let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pdfrust clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &tex.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }

    /// Record copying the `w × h` render in slot `i` to `(x, y)` of `tex`.
    fn copy(&mut self, gpu: &Gpu, i: usize, tex: &Tex, (x, y, w, h): (u32, u32, u32, u32)) {
        self.dirty[i] = true;
        self.copies_recorded += 1;
        let src = self.slots[i].as_ref().unwrap().texture.clone();
        self.encoder(gpu).copy_texture_to_texture(
            src.as_image_copy(),
            wgpu::TexelCopyTextureInfo {
                texture: &tex.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
}

/// A job whose pieces have all been submitted, waiting for the batch's GPU
/// wait before it is handed to the UI.
struct Submitted {
    job: Encoded,
    tex: Tex,
    /// GPU time of earlier batches, ms.
    tile_ms: f32,
    /// Estimated GPU time of its pieces in the current batch, ms.
    est_in_batch: f32,
    pieces: usize,
}

pub(crate) fn raster_main(ctx: RasterCtx) {
    raster_loop(ctx);
    diag::set(St::RasterExit);
}

/// Threads that compile a new Vello renderer's pipelines (0: Vello's
/// choice, every core).
const VELLO_INIT_THREADS: usize = 4;

/// A new Vello renderer, or `None` after reporting that none can be made
/// (nothing can ever be rendered then: the UI is told, see
/// `Engine::device_lost`, as it would otherwise wait for its tiles forever).
fn make_renderer(ctx: &RasterCtx) -> Option<vello::Renderer> {
    diag::set(St::VelloInit);
    let t_init = Instant::now();
    // Four threads compile Vello's pipelines: as fast as one per core
    // (26-30 ms against 25 ms on 20 cores, warm driver cache; one thread
    // 70 ms) without a burst on every core, which would compete with the
    // UI when the renderer is made again after an idle trim, and with a
    // lower transient peak of the driver's compiler memory.
    // `PDFRUST_VELLO_INIT_THREADS=<n>`: measurement override.
    let init_threads = std::env::var("PDFRUST_VELLO_INIT_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(VELLO_INIT_THREADS);
    let init_threads = std::num::NonZeroUsize::new(init_threads);
    let renderer = vello::Renderer::new(
        &ctx.gpu.device,
        vello::RendererOptions {
            use_cpu: false,
            antialiasing_support: vello::AaSupport::area_only(),
            num_init_threads: init_threads,
            pipeline_cache: ctx.pipeline_cache.as_ref().map(|c| c.cache.clone()),
        },
    );
    log::info!(
        "Vello renderer ready in {:.0} ms (pipeline cache {})",
        t_init.elapsed().as_secs_f64() * 1e3,
        ctx.pipeline_cache.as_ref().map_or("off", |c| c.state())
    );
    if let Some(c) = &ctx.pipeline_cache {
        c.save();
    }
    crate::memlog::mark("Vello renderer", Some(&ctx.gpu.device));
    match renderer {
        Ok(mut r) => {
            r.set_small_buffers(true);
            ctx.shared.renderer_alive.store(true, Ordering::Release);
            Some(r)
        }
        Err(e) => {
            log::error!("failed to create the Vello renderer: {e}");
            *ctx.shared.fatal.lock() = Some(format!("the GPU renderer could not be created: {e}"));
            (ctx.wake)();
            None
        }
    }
}

/// Wait for the engine to shut down (after a fatal error).
fn wait_for_shutdown(shared: &Shared) {
    let mut s = shared.sched.lock();
    while !s.shutdown {
        shared.raster_cv.wait(&mut s);
    }
}

fn raster_loop(ctx: RasterCtx) {
    // Made on demand (`RendererWish`): none while there is no document.
    let mut renderer: Option<vello::Renderer> = None;
    let mut scratch = Scratch::new(scratch_cap(ctx.shared.vram_budget));
    let mut probe = GpuProbe::new(&ctx.gpu);
    let mut batch = Batch::default();
    // Jobs fully submitted in the current batch.
    let mut submitted: Vec<Submitted> = Vec::new();
    loop {
        if ctx.gpu.is_lost() {
            // Nothing submitted to a lost device completes: drop it all (the
            // UI stops the workers and the application rebuilds the engine).
            log::warn!("raster thread stops: GPU device lost");
            submitted.clear();
            break;
        }
        // Light jobs share one GPU wait: while the batch has room, take the
        // next ready job without waiting for the GPU first.
        let next = if batch.pieces == 0 {
            diag::set(St::RasterNext);
            // Idle scratch targets are released after a while.
            match next_job(&ctx.shared, scratch.held().then_some(SCRATCH_IDLE)) {
                Next::Job(j) => Some(*j),
                Next::Empty => {
                    scratch.release(&ctx.gpu);
                    continue;
                }
                Next::Renderer(RendererWish::Warm) => {
                    if renderer.is_none() {
                        renderer = make_renderer(&ctx);
                        if renderer.is_none() {
                            wait_for_shutdown(&ctx.shared);
                            return;
                        }
                    }
                    continue;
                }
                Next::Renderer(_) => {
                    scratch.release(&ctx.gpu);
                    ctx.shared.renderer_alive.store(false, Ordering::Release);
                    if renderer.take().is_some() {
                        // Vello's buffer pool goes with it (GPU memory is
                        // freed once the device is polled).
                        let _ = ctx.gpu.device.poll(wgpu::PollType::Poll);
                        log::info!("Vello renderer released (idle)");
                        crate::memlog::mark("Vello renderer released", Some(&ctx.gpu.device));
                    }
                    continue;
                }
                Next::Shutdown => None,
            }
        } else {
            diag::set(St::RasterTry);
            match try_next_job(&ctx.shared) {
                Next::Job(j) => Some(*j),
                Next::Empty | Next::Renderer(_) => {
                    end_batch(&ctx, &mut batch, &mut scratch, &mut probe, &mut submitted, None);
                    continue;
                }
                Next::Shutdown => None,
            }
        };
        let Some(mut job) = next else { break };
        if renderer.is_none() {
            renderer = make_renderer(&ctx);
            if renderer.is_none() {
                drop(job);
                wait_for_shutdown(&ctx.shared);
                return;
            }
        }
        let renderer = renderer.as_mut().expect("made above");
        // One slot freed in the ready queue.
        ctx.shared.work_cv.notify_one();
        diag::set(St::RasterCreateTex);
        let tex = match job.tex.take() {
            Some(t) => t,
            None => match try_acquire(&ctx, &job) {
                Some(t) => t,
                None => {
                    // Over the VRAM budget: hand finished work to the UI
                    // (so it can evict) before waiting for room.
                    if batch.pieces > 0 {
                        end_batch(&ctx, &mut batch, &mut scratch, &mut probe, &mut submitted, None);
                    }
                    diag::set(St::RasterAcquire);
                    match acquire(&ctx, &job) {
                        Some(t) => t,
                        None => continue,
                    }
                }
            },
        };
        if std::mem::take(&mut job.clear) {
            scratch.clear_white(&ctx.gpu, &tex, ctx.shared.paper.load(Ordering::Relaxed).to_be_bytes());
        }
        let mut tile_ms = job.gpu_ms;
        let mut est_in_batch = 0.0f32;
        let n_pieces = job.pieces.len();
        // Pieces are submitted back to back while their estimated GPU time
        // stays within TARGET_JOB_MS; then we wait for the GPU. So at most one
        // such batch ("GPU job") is ever queued ahead of the compositor.
        // Between batches the job may be preempted by a better-ranked one.
        let mut queue: VecDeque<Piece> = std::mem::take(&mut job.pieces).into();
        let mut outcome = Preempt::Continue;
        while let Some(piece) = queue.pop_front() {
            let segs = piece.scene.encoding().n_path_segments;
            let px = piece.w as u64 * piece.h as u64;
            let est = ctx.shared.cost_model().estimate_ms(segs, px);
            if batch.pieces > 0 && batch.est_ms + est > TARGET_JOB_MS {
                let share = if batch.est_ms > 0.0 { est_in_batch / batch.est_ms } else { 1.0 };
                let (ms, ok) =
                    end_batch(&ctx, &mut batch, &mut scratch, &mut probe, &mut submitted, Some(&job.wish.key));
                tile_ms += ms * share;
                est_in_batch = 0.0;
                if !ok {
                    // This job's earlier pieces were in the batch that did
                    // not complete.
                    outcome = Preempt::Failed;
                    drop(piece.scene);
                    break;
                }
                diag::set(St::RasterPreempt);
                outcome = check_preempt(&ctx.shared, &job.wish.key, job.epoch, job.rev);
                if !matches!(outcome, Preempt::Continue) {
                    queue.push_front(piece);
                    break;
                }
            }
            if batch.pieces == 0 {
                probe.begin(&ctx.gpu);
            }
            let whole = piece.x == 0 && piece.y == 0 && piece.w == tex.width && piece.h == tex.height;
            let slot = (!whole).then(|| scratch.slot(&ctx, piece.w, piece.h));
            let target = match slot {
                None => &tex.view,
                Some(i) => &scratch.slots[i].as_ref().unwrap().view,
            };
            let params = vello::RenderParams {
                base_color: {
                    let [r, g, b, a] = ctx.shared.paper.load(Ordering::Relaxed).to_be_bytes();
                    peniko::Color::from_rgba8(r, g, b, a)
                },
                width: piece.w,
                height: piece.h,
                antialiasing_method: vello::AaConfig::Area,
            };
            // Small buffers until a scene needs the full ones; those are kept
            // as long as the renderer (it goes with an idle trim).
            if !piece.small && renderer.small_buffers() {
                log::info!("dense content: Vello's full-size buffers from here on");
                renderer.set_small_buffers(false);
            }
            let t_submit = Instant::now();
            diag::set(St::RasterRender);
            if let Err(e) = renderer.render_to_texture(&ctx.gpu.device, &ctx.gpu.queue, &piece.scene, target, &params) {
                // The texture would miss this piece: never deliver it.
                log::error!("vello render of {:?} failed: {e}", job.wish.key);
                outcome = Preempt::Failed;
                drop(piece.scene);
                break;
            }
            let submit_ms = t_submit.elapsed().as_secs_f32() * 1e3;
            if let Some(i) = slot {
                scratch.copy(&ctx.gpu, i, &tex, (piece.x, piece.y, piece.w, piece.h));
            }
            drop(piece.scene);
            batch.pieces += 1;
            batch.segs += segs as u64;
            batch.dense += CostModel::dense_term(segs, px);
            batch.est_ms += est;
            batch.submit_ms = batch.submit_ms.max(submit_ms);
            batch.px += px;
            est_in_batch += est;
        }
        match outcome {
            Preempt::Continue => {
                submitted.push(Submitted { job, tex, tile_ms, est_in_batch, pieces: n_pieces });
            }
            Preempt::Yield => {
                // Back into the ready queue with its partial texture.
                let mut s = ctx.shared.sched.lock();
                if s.epoch == job.epoch && !s.shutdown {
                    s.active.insert(job.wish.key, Stage::Ready);
                    job.pieces = queue.into();
                    job.tex = Some(tex);
                    job.gpu_ms = tile_ms;
                    s.ready.push(job);
                    continue;
                }
                drop(s);
                let mut pool = ctx.shared.pool.lock();
                pool.put(tex);
                ctx.shared.pool_free.store(pool.free_bytes, Ordering::Relaxed);
            }
            Preempt::Abort => {
                {
                    let mut s = ctx.shared.sched.lock();
                    if s.epoch == job.epoch {
                        s.active.remove(&job.wish.key);
                    }
                }
                // Outdated content: the key may still be wished.
                ctx.shared.work_cv.notify_one();
                ctx.shared.stats.lock().dropped += 1;
                for p in queue {
                    drop(p.scene);
                }
                let mut pool = ctx.shared.pool.lock();
                pool.put(tex);
                ctx.shared.pool_free.store(pool.free_bytes, Ordering::Relaxed);
            }
            Preempt::Failed => {
                // Copies of this job's pieces may still be recorded: submit
                // them before the texture can be reused (queue order then
                // puts them before any later render into it).
                scratch.flush(&ctx.gpu);
                for p in queue {
                    drop(p.scene);
                }
                recycle_tex(&ctx.shared, tex);
                fail_render(&ctx.shared, job.wish.key, job.epoch);
            }
        }
    }
    if ctx.gpu.is_lost() {
        // Pending copies would only fail; the targets go with the device.
        scratch.copies = None;
    }
    scratch.flush(&ctx.gpu);
    log::debug!(
        "raster thread: {} piece copies in {} submissions",
        scratch.copies_recorded,
        scratch.copy_submits
    );
    drop(scratch);
    ctx.shared.renderer_alive.store(false, Ordering::Release);
    drop(renderer);
}

/// Wait for the current batch, then hand all jobs completed in it to the UI.
/// `current` is the job still being submitted (for logging). Returns the
/// batch's GPU time, ms, and whether the batch completed: if it did not
/// (GPU timeout, device lost) none of its jobs is delivered (their textures
/// go back to the pool, the keys are retried), and the caller must treat
/// `current` as failed too.
fn end_batch(
    ctx: &RasterCtx,
    batch: &mut Batch,
    scratch: &mut Scratch,
    probe: &mut GpuProbe,
    submitted: &mut Vec<Submitted>,
    current: Option<&JobKey>,
) -> (f32, bool) {
    scratch.flush(&ctx.gpu);
    let est = batch.est_ms;
    let (ms, ok) = if batch.pieces > 0 {
        finish_batch(ctx, batch, probe, current.or(submitted.last().map(|s| &s.job.wish.key)))
    } else {
        (0.0, true)
    };
    for mut sub in submitted.drain(..) {
        if !ok {
            recycle_tex(&ctx.shared, sub.tex);
            fail_render(&ctx.shared, sub.job.wish.key, sub.job.epoch);
            continue;
        }
        if est > 0.0 {
            sub.tile_ms += ms * sub.est_in_batch / est;
        }
        deliver(ctx, sub);
    }
    (ms, ok)
}

/// Hand a finished texture to the UI thread.
fn deliver(ctx: &RasterCtx, sub: Submitted) {
    let Submitted { job, tex, tile_ms, pieces, .. } = sub;
    if pieces > 1 {
        log::debug!("tile {:?}: {pieces} pieces, {tile_ms:.2} ms", job.wish.key);
    }
    ctx.shared.last_tile_ms.store(tile_ms.to_bits(), Ordering::Relaxed);
    {
        let mut st = ctx.shared.stats.lock();
        st.tile_ms_max = st.tile_ms_max.max(tile_ms);
        match job.wish.key {
            JobKey::Tile(_) => st.tiles += 1,
            JobKey::Preview { .. } => st.previews += 1,
        }
        st.peak_vram_bytes = ctx.shared.vram_peak.load(Ordering::Relaxed);
    }
    diag::set(St::Deliver);
    let (wake, current) = {
        let mut s = ctx.shared.sched.lock();
        if s.epoch == job.epoch {
            s.active.insert(job.wish.key, Stage::Sent);
            s.render_failures.remove(&job.wish.key);
        }
        // Rasterized from the page's final content (no draft, no newer revision).
        let page = job.wish.key.page();
        let current = s.epoch == job.epoch
            && s.rev(page) == job.rev
            && s.pages.peek_ref(page).is_some_and(|c| !c.is_draft());
        (s.epoch == job.epoch && s.wants_wake(&job.wish.key), current)
    };
    if let (JobKey::Preview { page, .. }, true) = (job.wish.key, current) {
        capture_preview(ctx, job.epoch, page, &tex);
    }
    if ctx
        .shared
        .done_tx
        .send(Done { epoch: job.epoch, rev: job.rev, key: job.wish.key, tex: Some(tex), seeded: false })
        .is_ok()
        && wake
    {
        diag::set(St::Wake);
        (ctx.wake)();
    }
}

/// If capture is on for this document and page: copy the finished preview
/// into a mappable buffer (submitted here, on the thread that renders into
/// textures, so no later render can overwrite it first) and hand the buffer
/// to the helper thread. Never waits.
fn capture_preview(ctx: &RasterCtx, epoch: u64, page: u32, tex: &Tex) {
    // The filter runs outside the lock (the UI thread sets it).
    let filter = ctx.shared.capture.lock().as_ref().filter(|c| c.epoch == epoch).map(|c| c.filter.clone());
    if !filter.is_some_and(|f| f(page)) {
        return;
    }
    let Some(tx) = ctx.shared.helper_tx.lock().clone() else { return };
    let (w, h) = (tex.width, tex.height);
    let padded = (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = ctx.gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pdfrust preview readback"),
        size: padded as u64 * h as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = ctx.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pdfrust preview readback") });
    enc.copy_texture_to_buffer(
        tex.texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    ctx.gpu.queue.submit([enc.finish()]);
    let _ = tx.send(HelperMsg::Capture(CaptureJob { epoch, page, width: w, height: h, padded, buffer }));
}

/// The GPU helper thread, so that neither the UI thread nor the raster
/// thread waits for stored-preview work. Normal priority like the raster
/// thread: its work items are short, and below normal it was starved for
/// seconds on a loaded machine, defeating the point of stored previews.
/// - uploads stored previews handed over by `Engine::seed_preview` (also
///   while the raster thread is still creating Vello's pipelines, which can
///   take seconds on a cold start) and passes them to the UI as seeded
///   previews;
/// - maps preview readback buffers as their copies finish (polling the
///   device every millisecond while any is pending, never with a blocking
///   wait) and hands the pixels to the UI.
///
/// Ends when its queue closes (pending readbacks are dropped).
pub(crate) fn helper_main(
    gpu: Gpu,
    shared: Arc<Shared>,
    factory: TexFactory,
    rx: crossbeam_channel::Receiver<HelperMsg>,
    out: Sender<(u64, PreviewPixels)>,
) {
    // State per readback: 0 = mapping, 1 = mapped, 2 = failed.
    let mut pending: Vec<(CaptureJob, Arc<std::sync::atomic::AtomicU8>, Instant)> = Vec::new();
    let mut uploaded = false;
    let handle = |msg: HelperMsg, pending: &mut Vec<_>, uploaded: &mut bool| match msg {
        HelperMsg::Capture(job) => {
            let state = Arc::new(std::sync::atomic::AtomicU8::new(0));
            let st = state.clone();
            job.buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                st.store(if r.is_ok() { 1 } else { 2 }, Ordering::Release);
            });
            pending.push((job, state, Instant::now()));
        }
        HelperMsg::Seed(seed) => *uploaded |= upload_seed(&gpu, &shared, &factory, seed),
    };
    loop {
        if pending.is_empty() {
            match rx.recv() {
                Ok(m) => handle(m, &mut pending, &mut uploaded),
                Err(_) => return,
            }
        }
        loop {
            match rx.try_recv() {
                Ok(m) => handle(m, &mut pending, &mut uploaded),
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => return,
            }
        }
        if gpu.is_lost() && !pending.is_empty() {
            // No readback of a lost device ever completes.
            log::debug!("{} preview readbacks dropped: GPU device lost", pending.len());
            pending.clear();
        }
        let mut wake = std::mem::take(&mut uploaded);
        if wake {
            // Flush the uploads now rather than with the next frame's submit.
            gpu.queue.submit([]);
        }
        if !pending.is_empty() {
            let _ = gpu.device.poll(wgpu::PollType::Poll);
        }
        let mut i = 0;
        while i < pending.len() {
            let state = pending[i].1.load(Ordering::Acquire);
            let expired = pending[i].2.elapsed() > Duration::from_secs(20);
            if state == 0 && !expired {
                i += 1;
                continue;
            }
            let (job, _, _) = pending.swap_remove(i);
            if state != 1 {
                log::warn!("preview readback of page {} failed", job.page);
                continue;
            }
            let row = (job.width * 4) as usize;
            let mut rgba = Vec::with_capacity(row * job.height as usize);
            if let Ok(view) = job.buffer.slice(..).get_mapped_range() {
                for y in 0..job.height as usize {
                    let start = y * job.padded as usize;
                    rgba.extend_from_slice(&view[start..start + row]);
                }
            }
            job.buffer.unmap();
            if rgba.len() == row * job.height as usize {
                let px = PreviewPixels { page: job.page, width: job.width, height: job.height, rgba };
                wake |= out.send((job.epoch, px)).is_ok();
            }
        }
        if wake {
            (shared.wake)();
        }
        if !pending.is_empty() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Upload one stored preview into a texture and hand it to the UI as a
/// seeded preview. Best effort: skipped over the VRAM budget, or when the
/// document changed meanwhile.
fn upload_seed(gpu: &Gpu, shared: &Shared, factory: &TexFactory, seed: Seed) -> bool {
    if gpu.is_lost() || shared.sched.lock().epoch != seed.epoch {
        return false;
    }
    let bytes = seed.width as u64 * seed.height as u64 * 4;
    let tex = {
        let mut pool = shared.pool.lock();
        let t = pool.take(seed.width, seed.height);
        shared.pool_free.store(pool.free_bytes, Ordering::Relaxed);
        t
    };
    let tex = match tex {
        Some(t) => t,
        None if shared.vram.load(Ordering::Relaxed) + bytes <= shared.vram_budget => factory.create(seed.width, seed.height),
        None => return false,
    };
    gpu.queue.write_texture(
        tex.texture.as_image_copy(),
        &seed.rgba,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(seed.width * 4), rows_per_image: Some(seed.height) },
        wgpu::Extent3d { width: seed.width, height: seed.height, depth_or_array_layers: 1 },
    );
    shared.done_tx.send(Done { epoch: seed.epoch, rev: 0, key: seed.key, tex: Some(tex), seeded: true }).is_ok()
}

enum Next {
    Job(Box<Encoded>),
    Empty,
    /// The UI's [`RendererWish`] (`next_job` only).
    Renderer(RendererWish),
    Shutdown,
}

/// Take the best-ranked ready job, dropping the ones no longer wished for.
/// Never waits.
fn try_next_job(shared: &Shared) -> Next {
    let mut garbage = Vec::new();
    let res = {
        let mut s = shared.sched.lock();
        if s.shutdown {
            return Next::Shutdown;
        }
        match pick_ready(shared, &mut s, &mut garbage) {
            Some(j) => Next::Job(Box::new(j)),
            None => Next::Empty,
        }
    };
    for e in garbage {
        for p in e.pieces {
            drop(p.scene);
        }
    }
    res
}

/// Remove and return the best-ranked ready job of the current epoch and
/// revision; outdated or unwanted ones go to `garbage`.
fn pick_ready(shared: &Shared, s: &mut Sched, garbage: &mut Vec<Encoded>) -> Option<Encoded> {
    let epoch = s.epoch;
    let mut best: Option<(usize, u32)> = None;
    let ready = std::mem::take(&mut s.ready);
    let mut keep = Vec::with_capacity(ready.len());
    let n_garbage = garbage.len();
    for e in ready {
        // Encoded from content that has been replaced since: drop it so
        // the wish is encoded again from the current content.
        let rank = if e.epoch == epoch && e.rev == s.rev(e.wish.key.page()) {
            s.rank.get(&e.wish.key).copied()
        } else {
            None
        };
        match rank {
            Some(r) => {
                if best.is_none_or(|(_, br)| r < br) {
                    best = Some((keep.len(), r));
                }
                keep.push(e);
            }
            None => {
                if e.epoch == epoch {
                    s.active.remove(&e.wish.key);
                }
                garbage.push(e);
            }
        }
    }
    s.ready = keep;
    if garbage.len() > n_garbage {
        shared.stats.lock().dropped += (garbage.len() - n_garbage) as u64;
        // Room in the ready queue, and keys of outdated jobs that may
        // still be wished.
        shared.work_cv.notify_all();
    }
    let (i, _) = best?;
    let job = s.ready.swap_remove(i);
    s.active.insert(job.wish.key, Stage::Raster);
    Some(job)
}

/// Next encoded job in wish order; drops the ones no longer wished for.
/// Waits for one, at most `idle` if given (then `Next::Empty`). A
/// [`RendererWish`] other than `Keep` is returned (and reset) as soon as it
/// is made, unless a job is ready.
fn next_job(shared: &Shared, idle: Option<Duration>) -> Next {
    let deadline = idle.map(|d| Instant::now() + d);
    let mut garbage = Vec::new();
    let mut s = shared.sched.lock();
    loop {
        if s.shutdown {
            return Next::Shutdown;
        }
        if s.renderer != RendererWish::Keep && s.ready.is_empty() {
            return Next::Renderer(std::mem::take(&mut s.renderer));
        }
        if let Some(job) = pick_ready(shared, &mut s, &mut garbage) {
            drop(s);
            for e in garbage {
                for p in e.pieces {
                    drop(p.scene);
                }
            }
            return Next::Job(Box::new(job));
        }
        if !garbage.is_empty() {
            // Free scene memory without holding the lock.
            drop(s);
            for e in garbage.drain(..) {
                for p in e.pieces {
                    drop(p.scene);
                }
            }
            s = shared.sched.lock();
            continue;
        }
        match deadline {
            None => shared.raster_cv.wait(&mut s),
            Some(d) => {
                if shared.raster_cv.wait_until(&mut s, d).timed_out() {
                    return Next::Empty;
                }
            }
        }
    }
}

/// A texture for `job` if one is available without waiting for the UI.
fn try_acquire(ctx: &RasterCtx, job: &Encoded) -> Option<Tex> {
    let sh = &ctx.shared;
    let (w, h) = (job.wish.spec.width, job.wish.spec.height);
    let bytes = w as u64 * h as u64 * 4;
    let mut dropped = Vec::new();
    {
        let mut pool = sh.pool.lock();
        if let Some(t) = pool.take(w, h) {
            sh.pool_free.store(pool.free_bytes, Ordering::Relaxed);
            return Some(t);
        }
        let used = sh.vram.load(Ordering::Relaxed);
        if used + bytes > sh.vram_budget {
            pool.release(used + bytes - sh.vram_budget, None, &mut dropped);
            sh.pool_free.store(pool.free_bytes, Ordering::Relaxed);
        }
    }
    drop(dropped);
    (sh.vram.load(Ordering::Relaxed) + bytes <= sh.vram_budget).then(|| ctx.factory.create(w, h))
}

/// Longest the raster thread waits for the UI to make room in the VRAM
/// budget before it allocates over the budget. Everything the UI cannot
/// evict is on screen (it never evicts what it drew this frame), so waiting
/// longer could only end in a livelock.
const ACQUIRE_MAX_WAIT: Duration = Duration::from_millis(250);

/// What `acquire` does after waiting `waited` for room in the budget.
#[derive(Debug, PartialEq, Eq)]
enum AcquireStep {
    /// Ask the UI to evict (once) and wait a little more.
    Wait,
    /// Give up waiting: allocate over the budget.
    OverBudget,
}

/// Wait for room after the last over-budget allocation was less than
/// [`OVER_BUDGET_RECENT`] ago (the UI evidently cannot make room).
const ACQUIRE_SHORT_WAIT: Duration = Duration::from_millis(16);
const OVER_BUDGET_RECENT: Duration = Duration::from_secs(1);

/// `since_over`: time since the last over-budget allocation, if any.
fn acquire_step(waited: Duration, since_over: Option<Duration>) -> AcquireStep {
    let limit = match since_over {
        Some(d) if d < OVER_BUDGET_RECENT => ACQUIRE_SHORT_WAIT,
        _ => ACQUIRE_MAX_WAIT,
    };
    if waited >= limit {
        AcquireStep::OverBudget
    } else {
        AcquireStep::Wait
    }
}

thread_local! {
    /// When the raster thread last allocated over the budget.
    static LAST_OVER_BUDGET: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Get a texture for `job` within the VRAM budget, waiting (at most
/// [`ACQUIRE_MAX_WAIT`]) for the UI to evict, then over the budget. `None`
/// if the job became unwanted meanwhile or the device is lost.
fn acquire(ctx: &RasterCtx, job: &Encoded) -> Option<Tex> {
    let sh = &ctx.shared;
    let (w, h) = (job.wish.spec.width, job.wish.spec.height);
    let bytes = w as u64 * h as u64 * 4;
    let mut woke = false;
    let t0 = Instant::now();
    loop {
        if let Some(t) = try_acquire(ctx, job) {
            sh.raster_need.store(0, Ordering::Relaxed);
            return Some(t);
        }
        // Over budget: ask the UI thread to evict, then re-check.
        sh.raster_need.store(bytes, Ordering::Relaxed);
        if !woke {
            // The UI thread evicts in `prepare`; make sure one happens.
            (ctx.wake)();
            woke = true;
        }
        let mut s = sh.sched.lock();
        let outdated = s.rev(job.wish.key.page()) != job.rev;
        if s.shutdown || s.epoch != job.epoch || !s.rank.contains_key(&job.wish.key) || outdated || ctx.gpu.is_lost() {
            if s.epoch == job.epoch {
                s.active.remove(&job.wish.key);
            }
            sh.raster_need.store(0, Ordering::Relaxed);
            drop(s);
            sh.work_cv.notify_one();
            return None;
        }
        let since_over = LAST_OVER_BUDGET.with(|c| c.get()).map(|t| t.elapsed());
        if acquire_step(t0.elapsed(), since_over) == AcquireStep::OverBudget {
            drop(s);
            sh.raster_need.store(0, Ordering::Relaxed);
            LAST_OVER_BUDGET.with(|c| c.set(Some(Instant::now())));
            let n = {
                let mut st = sh.stats.lock();
                st.over_budget += 1;
                st.over_budget
            };
            if n == 1 || n.is_multiple_of(100) {
                log::warn!(
                    "VRAM budget of {} MiB too small for what is on screen: texture #{n} allocated over it ({} MiB in use)",
                    sh.vram_budget >> 20,
                    sh.vram.load(Ordering::Relaxed) >> 20
                );
            }
            return Some(ctx.factory.create(w, h));
        }
        diag::set(St::RasterAcquire);
        sh.raster_cv.wait_for(&mut s, Duration::from_millis(4));
    }
}

/// How `wait_gpu` waits (`PDFRUST_GPU_WAIT`): `sleep` (default) = poll
/// every 100 µs sleep; `hybrid` = sleep towards the expected end, then poll
/// with yields; `spin` = poll continuously (measurement only).
///
/// `hybrid` returns 0.2-0.3 ms sooner per GPU job (a 100 µs sleep really
/// takes about 0.5 ms here), but it is not the default, for two reasons.
///
/// 1. It hung the engine test suite (20 tests, each creating its own
///    device, in one process) in about 1 run of 10. Diagnosed with
///    `PDFRUST_WATCHDOG` (see `diag.rs`): at the stall every thread of every
///    engine sits inside a wgpu/Vulkan call (`queue.submit`, Vello's
///    `render_to_texture`, texture creation, `device.poll(Wait)`), and so do
///    all the tests still creating their device (`request_device`); nobody
///    is in the `wait_gpu` poll loop, no scheduler lock is held, the worker
///    pumps are idle with full queues. Each stall began exactly while one
///    test was inside `vkCreateDevice` and other devices were rendering;
///    with one shared device for all tests (`PDFRUST_TEST_GPU=shared`): 0 of
///    30 runs, with device creation serialized but still concurrent with
///    rendering (`=serial`): 2 of 30. The `device_race` example reproduces
///    the same freeze without the engine (devices created and dropped while
///    other devices submit and poll). So it is a deadlock in the Vulkan
///    driver (NVIDIA, this machine) between device creation/destruction and
///    work on other devices of the same process; frequent polling makes it
///    much more likely, it is not a lock or wakeup bug of the engine and not
///    starvation. The application creates its one device before any engine
///    thread exists and never another, so it cannot hit it; the tests now
///    create their devices one by one before any of them renders
///    (tests/engine.rs `gpu`).
/// 2. Measured in the application there is no gain beyond the noise (see
///    out/OPTIMIZATIONS.md, wave 2): batches are 2-3 ms since wave 1, and
///    view-ready times and the scroll benchmark were the same with both.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WaitMode {
    Hybrid,
    Sleep,
    Spin,
}

fn wait_mode() -> WaitMode {
    static MODE: std::sync::OnceLock<WaitMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("PDFRUST_GPU_WAIT").as_deref() {
        Ok("hybrid") => WaitMode::Hybrid,
        Ok("spin") => WaitMode::Spin,
        _ => WaitMode::Sleep,
    })
}

/// Wait for all submitted GPU work without holding wgpu locks across the wait
/// (a blocking `device.poll` would stall the UI thread's present). `expect_ms`
/// is the estimated GPU time: the thread sleeps (high-resolution timer) until
/// shortly before it and then polls, yielding between polls. Returns the
/// elapsed milliseconds, the number of polls and whether the work completed
/// (false after [`GPU_TIMEOUT`] or when the device is lost).
fn wait_gpu(gpu: &Gpu, expect_ms: f32) -> (f32, u32, bool) {
    let t0 = Instant::now();
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    diag::set(St::WaitRegister);
    gpu.queue.on_submitted_work_done(move || d.store(true, Ordering::Release));
    let mode = wait_mode();
    let mut polls = 0u32;
    let completed = loop {
        diag::set(St::WaitPoll);
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        polls += 1;
        if done.load(Ordering::Acquire) {
            break true;
        }
        if gpu.is_lost() {
            break false;
        }
        let el = t0.elapsed();
        if el > GPU_TIMEOUT {
            log::error!("GPU job did not finish within {GPU_TIMEOUT:?}; its tiles are dropped");
            break false;
        }
        let el_ms = el.as_secs_f32() * 1e3;
        match mode {
            WaitMode::Sleep => {
                diag::set(St::WaitSleep);
                std::thread::sleep(Duration::from_micros(100))
            }
            WaitMode::Spin => std::hint::spin_loop(),
            WaitMode::Hybrid => {
                // Sleep through the first half of the estimate (the std
                // sleep is a high-resolution waitable timer on Windows 10+;
                // only half, so an estimate that is too high cannot inflate
                // the measurement the cost model learns from). Then poll
                // with yields; long past the estimate, back off to short
                // sleeps so a misestimated job does not burn a core.
                let ahead = expect_ms * 0.5 - 0.2 - el_ms;
                if ahead > 0.15 {
                    diag::set(St::WaitSleep);
                    std::thread::sleep(Duration::from_secs_f32(ahead.min(2.0) / 1e3));
                } else if el_ms < expect_ms * 1.5 + 1.0 {
                    diag::set(St::WaitYield);
                    let until = Instant::now() + Duration::from_micros(20);
                    while Instant::now() < until {
                        std::thread::yield_now();
                    }
                } else {
                    diag::set(St::WaitBackoff);
                    std::thread::sleep(Duration::from_micros(200));
                }
            }
        }
    };
    diag::progress();
    (t0.elapsed().as_secs_f32() * 1e3, polls, completed)
}

/// Longest wait for one GPU job before its tiles are given up.
const GPU_TIMEOUT: Duration = Duration::from_secs(20);

/// Optional GPU timestamps around each batch (`PDFRUST_GPU_PROBE=1`): the
/// real GPU time of a batch, to compare with how long `wait_gpu` took.
/// Measurement only (reading the result blocks on a buffer map).
struct GpuProbe {
    inner: Option<ProbeInner>,
    open: bool,
    n: u64,
    gpu_ms: f64,
    wait_ms: f64,
    over_ms: f64,
}

struct ProbeInner {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    period_ns: f32,
}

impl GpuProbe {
    fn new(gpu: &Gpu) -> Self {
        let on = std::env::var_os("PDFRUST_GPU_PROBE").is_some()
            && gpu.device.features().contains(wgpu::Features::TIMESTAMP_QUERY);
        let inner = on.then(|| ProbeInner {
            set: gpu.device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("pdfrust probe"),
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            }),
            resolve: gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pdfrust probe resolve"),
                size: 16,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            read: gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pdfrust probe read"),
                size: 16,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            period_ns: gpu.queue.get_timestamp_period(),
        });
        Self { inner, open: false, n: 0, gpu_ms: 0.0, wait_ms: 0.0, over_ms: 0.0 }
    }

    fn mark(gpu: &Gpu, p: &ProbeInner, index: u32, resolve: bool) {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        {
            let _pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pdfrust probe"),
                timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
                    query_set: &p.set,
                    beginning_of_pass_write_index: Some(index),
                    end_of_pass_write_index: None,
                }),
            });
        }
        if resolve {
            enc.resolve_query_set(&p.set, 0..2, &p.resolve, 0);
            enc.copy_buffer_to_buffer(&p.resolve, 0, &p.read, 0, 16);
        }
        gpu.queue.submit([enc.finish()]);
    }

    fn begin(&mut self, gpu: &Gpu) {
        if let Some(p) = &self.inner {
            Self::mark(gpu, p, 0, false);
            self.open = true;
        }
    }

    /// Before the wait: the closing timestamp.
    fn end(&mut self, gpu: &Gpu) {
        if let (Some(p), true) = (&self.inner, self.open) {
            Self::mark(gpu, p, 1, true);
        }
    }

    /// After the wait: read the batch's GPU time.
    fn read(&mut self, gpu: &Gpu, wait_ms: f32) {
        let (Some(p), true) = (&self.inner, self.open) else { return };
        self.open = false;
        let slice = p.read.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
        let ts: [u64; 2] = match slice.get_mapped_range() {
            Ok(data) => bytemuck::pod_read_unaligned(&data[..16]),
            Err(_) => return,
        };
        p.read.unmap();
        let gpu_ms = ts[1].saturating_sub(ts[0]) as f64 * p.period_ns as f64 / 1e6;
        self.n += 1;
        self.gpu_ms += gpu_ms;
        self.wait_ms += wait_ms as f64;
        self.over_ms += (wait_ms as f64 - gpu_ms).max(0.0);
        if self.n.is_multiple_of(50) {
            log::info!(
                "gpu probe: {} batches, GPU {:.1} ms, waited {:.1} ms, mean overshoot {:.3} ms per batch",
                self.n,
                self.gpu_ms,
                self.wait_ms,
                self.over_ms / self.n as f64
            );
        }
    }
}

/// Pieces submitted since the last wait for the GPU.
#[derive(Default)]
struct Batch {
    pieces: u32,
    segs: u64,
    dense: f32,
    est_ms: f32,
    submit_ms: f32,
    px: u64,
}

/// Wait for the batch on the GPU, record it as one GPU job and refine the
/// cost model. Returns the measured milliseconds and whether the batch
/// completed (an incomplete one teaches the cost model nothing).
fn finish_batch(ctx: &RasterCtx, batch: &mut Batch, probe: &mut GpuProbe, key: Option<&JobKey>) -> (f32, bool) {
    probe.end(&ctx.gpu);
    let (ms, polls, completed) = wait_gpu(&ctx.gpu, batch.est_ms);
    if !completed {
        probe.open = false;
        log::warn!("GPU job of {} pieces did not complete ({ms:.0} ms), {key:?}", batch.pieces);
        *batch = Batch::default();
        return (ms, false);
    }
    probe.read(&ctx.gpu, ms);
    if ms > TARGET_JOB_MS * 2.0 {
        log::debug!(
            "slow GPU job: {ms:.2} ms (estimated {:.2}), {} pieces, {} segments, {} px, {key:?}",
            batch.est_ms,
            batch.pieces,
            batch.segs,
            batch.px
        );
    }
    log::trace!("GPU job {ms:.3} ms (estimated {:.3}), {} pieces, {polls} polls", batch.est_ms, batch.pieces);
    if batch.segs >= LEARN_MIN_SEGS {
        let m = ctx.shared.cost_model();
        let work = (ms - PIECE_OVERHEAD_MS * batch.pieces as f32).max(ms * 0.2);
        if (batch.segs as f32 / batch.px.max(1) as f32) < LEARN_MAX_DENSITY {
            let obs = (work - m.q * batch.dense) / batch.segs as f32;
            let r = (m.r * 0.7 + obs.max(m.r * 0.25) * 0.3).clamp(1e-7, 1e-3);
            ctx.shared.cost.store(r.to_bits(), Ordering::Relaxed);
        } else if batch.dense > 0.0 {
            let obs = (work - m.r * batch.segs as f32) / batch.dense;
            let q = (m.q * 0.6 + obs.max(m.q * 0.25) * 0.4).clamp(1e-9, 1e-3);
            ctx.shared.cost_dense.store(q.to_bits(), Ordering::Relaxed);
        }
    }
    {
        let mut h = ctx.shared.job_hist.lock();
        let i = ((ms * 10.0) as usize).min(h.len() - 1);
        h[i] += 1;
    }
    let mut st = ctx.shared.stats.lock();
    st.gpu_jobs += 1;
    st.pieces += batch.pieces as u64;
    st.gpu_ms_total += ms as f64;
    st.gpu_ms_max = st.gpu_ms_max.max(ms);
    st.submit_ms_max = st.submit_ms_max.max(batch.submit_ms);
    *batch = Batch::default();
    (ms, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sized {
        bytes: usize,
        mapped: usize,
    }

    impl PageContent for Sized {
        fn encode_region(&self, _: &mut Scene, _: Rect, _: Affine) {}
        fn byte_size(&self) -> usize {
            self.bytes
        }
        fn mapped_bytes(&self) -> usize {
            self.mapped
        }
        fn item_count(&self) -> usize {
            0
        }
    }

    fn page(bytes: usize, mapped: usize) -> Arc<dyn PageContent> {
        Arc::new(Sized { bytes, mapped })
    }

    /// A loop that waits for another pool's work steals queued jobs of its
    /// own pool meanwhile: never one of the loops (see `start_loops`).
    #[test]
    fn no_loop_starts_inside_another() {
        thread_local!(static DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
        let other = Arc::new(rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap());
        for _ in 0..200 {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(6).build().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let tx = Mutex::new(tx);
            let other = other.clone();
            spawn_loops(&pool, 6, move || {
                let nested = DEPTH.replace(DEPTH.get() + 1) > 0;
                other.install(|| std::thread::sleep(Duration::from_micros(300)));
                DEPTH.set(DEPTH.get() - 1);
                tx.lock().send(nested).unwrap();
            });
            for _ in 0..6 {
                assert!(!rx.recv_timeout(Duration::from_secs(20)).unwrap(), "a loop was stolen by another");
            }
        }
    }

    #[test]
    fn page_cache_shrinks_to_the_pages_near_the_view() {
        let budget = PageBudget { ram: 10_000, mapped: 0 };
        let mut c = PageCache::default();
        for p in 0..10 {
            c.insert(p, page(100, 0), budget);
        }
        c.get(0);
        // Oldest first, never within two pages of the view, page 0 was used last.
        let gone: Vec<u32> = c.shrink(500, 5.0, 2.0).into_iter().map(|(p, _)| p).collect();
        assert_eq!(gone, [1, 2, 8, 9, 0]);
        assert_eq!((c.bytes, c.len()), (500, 5));
        assert!(c.shrink(0, 5.0, 2.0).is_empty());
        assert_eq!(c.shrink(400, 9.0, 0.0).len(), 1);
    }

    #[test]
    fn page_cache_budgets_ram_and_mapped_bytes_separately() {
        let budget = PageBudget { ram: 100, mapped: 1000 };
        let mut c = PageCache::default();
        // Mostly file-backed pages: four fit although their total size is
        // far above the RAM budget.
        for p in 0..4 {
            let ev = c.insert(p, page(220, 200), budget);
            assert!(ev.pages.is_empty(), "page {p} evicted others: {:?}", ev.pages.len());
        }
        assert_eq!((c.bytes, c.mapped), (80, 800));
        // A fifth exceeds the mapped budget: the least recently used mapped
        // page goes (page 0), RAM stays within budget.
        c.get(0);
        let ev = c.insert(4, page(225, 205), budget);
        let gone: Vec<u32> = ev.pages.iter().map(|(p, _)| *p).collect();
        assert_eq!(gone, vec![1]);
        assert_eq!((c.bytes, c.mapped), (80, 805));
        // A heap-only page over the RAM budget evicts by RAM, LRU first.
        let ev = c.insert(9, page(60, 0), budget);
        let gone: Vec<u32> = ev.pages.iter().map(|(p, _)| *p).collect();
        assert_eq!(gone, vec![2, 3]);
        assert!(c.bytes <= 100 && c.mapped <= 1000, "{} {}", c.bytes, c.mapped);
        assert!(c.contains(9) && c.contains(0) && c.contains(4));
        // Replacing a page updates both sums.
        c.insert(9, page(10, 0), budget);
        assert_eq!((c.bytes, c.mapped), (20 + 20 + 10, 405));
        // A page alone over a budget stays (the newest page is never evicted).
        let ev = c.insert(7, page(5000, 4000), budget);
        assert_eq!(ev.pages.len(), 3);
        assert!(c.contains(7));
    }

    fn wish(key: JobKey, w: u32, h: u32, scale: f64) -> Wish {
        Wish {
            key,
            spec: RasterSpec { width: w, height: h, scale, origin: (0.0, 0.0), page_w: 600.0, page_h: 800.0 },
        }
    }

    struct Items(usize);

    impl PageContent for Items {
        fn encode_region(&self, _: &mut Scene, _: Rect, _: Affine) {}
        fn byte_size(&self) -> usize {
            1
        }
        fn item_count(&self) -> usize {
            self.0
        }
    }

    #[test]
    fn dense_preview_waits_for_few_visible_tiles_and_wakes_follow_visibility() {
        let budget = PageBudget { ram: u64::MAX, mapped: u64::MAX };
        let preview = |page| JobKey::Preview { doc: 1, page };
        let tile = |page, x| JobKey::Tile(TileKey { doc: 1, page, scale: 0, x, y: 0 });
        let wishes = || {
            vec![
                wish(preview(0), 384, 512, 0.64),
                wish(preview(1), 384, 512, 0.64),
                // Page 0 at scale 5: two 1024² tiles = 2 * 0.087 of it.
                wish(tile(0, 0), 1024, 1024, 5.0),
                wish(tile(0, 1), 1024, 1024, 5.0),
                wish(tile(1, 0), 1024, 1024, 5.0),
                // Prefetch.
                wish(tile(0, 2), 1024, 1024, 5.0),
            ]
        };
        let mut s = Sched::default();
        // Not loaded yet: previews first.
        s.set_wishes(wishes(), 5);
        assert_eq!(s.rank[&preview(0)], 0);
        s.pages.insert(0, Arc::new(Items(150_000)), budget);
        s.pages.insert(1, Arc::new(Items(500)), budget);
        s.set_wishes(wishes(), 5);
        // Dense page 0: its preview goes after the visible tiles, but stays
        // visible; the light page's preview keeps its place.
        assert_eq!(s.rank[&preview(1)], 0);
        assert_eq!(s.rank[&preview(0)], 4);
        assert_eq!(s.rank[&tile(0, 0)], 1);
        assert_eq!(s.rank[&tile(0, 2)], 5);
        assert!(s.is_visible(&preview(0)) && s.is_visible(&tile(1, 0)));
        assert!(!s.is_visible(&tile(0, 2)));
        // Wakes: a prefetch tile does not wake the UI while visible work is
        // outstanding; the last outstanding result does.
        assert!(s.wants_wake(&tile(0, 0)));
        assert!(!s.wants_wake(&tile(0, 2)));
        for w in wishes() {
            s.active.insert(w.key, Stage::Sent);
        }
        assert!(s.wants_wake(&tile(0, 2)));
        // A page covered mostly by visible tiles keeps its preview first.
        let mut s = Sched::default();
        s.pages.insert(0, Arc::new(Items(150_000)), budget);
        let big: Vec<Wish> = (0..8).map(|x| wish(tile(0, x), 1024, 1024, 1.0)).collect();
        let mut ws = vec![wish(preview(0), 384, 512, 0.64)];
        ws.extend(big);
        s.set_wishes(ws, 9);
        assert_eq!(s.rank[&preview(0)], 0);
    }

    /// A `Shared` without any thread or GPU, counting its wakes.
    fn shared() -> (Arc<Shared>, Arc<AtomicUsize>, crossbeam_channel::Receiver<Done>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        let (tx, rx) = crossbeam_channel::unbounded();
        let budget = PageBudget { ram: u64::MAX, mapped: u64::MAX };
        let sh = Shared::new(2, 1 << 30, budget, Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }), tx);
        (Arc::new(sh), wakes, rx)
    }

    struct Source(Result<(), ()>);

    impl PageSource for Source {
        fn id(&self) -> u64 {
            7
        }
        fn page_count(&self) -> usize {
            4
        }
        fn page_size(&self, _: usize) -> pdfrust_core::kurbo::Size {
            pdfrust_core::kurbo::Size::new(600.0, 800.0)
        }
        fn load_page(&self, i: usize) -> Result<Arc<dyn PageContent>, pdfrust_core::SourceError> {
            match self.0 {
                Ok(()) => Ok(Arc::new(Items(i))),
                Err(()) => Err(pdfrust_core::SourceError::Invalid("broken page".into())),
            }
        }
    }

    fn take_load(sh: &Shared) -> (u32, Arc<dyn PageSource>, u64, u64) {
        match sh.sched.lock().take_task(4) {
            Some(Task::Load { page, source, epoch, gen }) => (page, source, epoch, gen),
            _ => panic!("expected a page load"),
        }
    }

    #[test]
    fn failed_page_load_wakes_the_ui() {
        let (sh, wakes, _rx) = shared();
        {
            let mut s = sh.sched.lock();
            s.reset(1, Some(Arc::new(Source(Err(())))));
            s.set_wishes(vec![wish(JobKey::Preview { doc: 7, page: 2 }, 64, 64, 0.1)], 1);
        }
        let (page, source, epoch, gen) = take_load(&sh);
        run_load(&sh, page, source, epoch, gen);
        assert!(sh.sched.lock().failed.contains(&2));
        assert_eq!(sh.failed_gen.load(Ordering::SeqCst), 1);
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "the UI must learn about the failed page");
    }

    #[test]
    fn panicking_encode_wakes_the_ui() {
        struct Panics;
        impl PageContent for Panics {
            fn encode_region(&self, _: &mut Scene, _: Rect, _: Affine) {
                panic!("broken content");
            }
            fn byte_size(&self) -> usize {
                1
            }
            fn item_count(&self) -> usize {
                1
            }
        }
        let (sh, wakes, _rx) = shared();
        let key = JobKey::Preview { doc: 7, page: 1 };
        let w = wish(key, 64, 64, 0.1);
        {
            let mut s = sh.sched.lock();
            s.reset(1, Some(Arc::new(Source(Ok(())))));
            s.set_wishes(vec![w], 1);
            s.active.insert(key, Stage::Encoding);
            s.encoding = 1;
        }
        // (Prints the caught panic.)
        run_encode(&sh, w, Arc::new(Panics), 1, 0);
        assert!(sh.sched.lock().failed.contains(&1));
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "the UI must learn about the failed page");
    }

    #[test]
    fn load_from_a_replaced_source_is_identified_by_generation_not_address() {
        let (sh, _wakes, _rx) = shared();
        {
            let mut s = sh.sched.lock();
            s.reset(1, Some(Arc::new(Source(Ok(())))));
            s.set_wishes(vec![wish(JobKey::Preview { doc: 7, page: 0 }, 64, 64, 0.1)], 1);
        }
        let (page, source, epoch, gen) = take_load(&sh);
        // An edit replaces the source while the load runs. Even if the new
        // source had the old one's address, the generation differs.
        let old = sh.sched.lock().source.clone();
        sh.sched.lock().replace_pages(old.unwrap(), &[0]);
        run_load(&sh, page, source, epoch, gen);
        {
            let s = sh.sched.lock();
            assert!(!s.pages.contains(0), "content of a replaced source must not be cached");
            assert!(!s.loading.contains(&0), "the page must be loadable again");
        }
        // Loaded again from the current source: cached.
        let (page, source, epoch, gen) = take_load(&sh);
        run_load(&sh, page, source, epoch, gen);
        assert!(sh.sched.lock().pages.contains(0));
    }

    #[test]
    fn failed_renders_are_retried_then_fail_the_page() {
        let (sh, wakes, rx) = shared();
        let key = JobKey::Tile(TileKey { doc: 7, page: 3, scale: 0, x: 0, y: 0 });
        sh.sched.lock().reset(1, None);
        for attempt in 1..=MAX_RENDER_ATTEMPTS {
            sh.sched.lock().active.insert(key, Stage::Raster);
            fail_render(&sh, key, 1);
            let s = sh.sched.lock();
            assert!(!s.active.contains_key(&key), "the key must be takeable again");
            assert_eq!(s.failed.contains(&3), attempt == MAX_RENDER_ATTEMPTS, "attempt {attempt}");
        }
        assert_eq!(wakes.load(Ordering::SeqCst), MAX_RENDER_ATTEMPTS as usize);
        assert_eq!(sh.stats.lock().render_failures, MAX_RENDER_ATTEMPTS as u64);
        assert!(rx.try_recv().is_err(), "nothing is delivered for a failed render");
        // A failure of an old document changes nothing.
        sh.sched.lock().reset(2, None);
        fail_render(&sh, key, 1);
        assert!(sh.sched.lock().failed.is_empty());
    }

    #[test]
    fn acquire_waits_a_bounded_time_then_goes_over_budget() {
        assert_eq!(acquire_step(Duration::ZERO, None), AcquireStep::Wait);
        assert_eq!(acquire_step(ACQUIRE_MAX_WAIT / 2, None), AcquireStep::Wait);
        assert_eq!(acquire_step(ACQUIRE_MAX_WAIT, None), AcquireStep::OverBudget);
        // Right after an over-budget allocation the UI evidently cannot
        // make room: wait only briefly.
        let recent = Some(Duration::from_millis(100));
        assert_eq!(acquire_step(ACQUIRE_SHORT_WAIT / 2, recent), AcquireStep::Wait);
        assert_eq!(acquire_step(ACQUIRE_SHORT_WAIT, recent), AcquireStep::OverBudget);
        assert_eq!(acquire_step(ACQUIRE_SHORT_WAIT, Some(OVER_BUDGET_RECENT * 2)), AcquireStep::Wait);
    }

    #[test]
    fn scratch_targets_stay_within_limits() {
        let full = MAX_RENDER_PX as u64 * MAX_RENDER_PX as u64 * 4;
        assert_eq!(scratch_cap(256 << 20), full);
        assert_eq!(scratch_cap(4 << 30), (4u64 << 30) / 8);
        assert_eq!(scratch_size(0, 0, 100, 300, 16384), (256, 512));
        assert_eq!(scratch_size(512, 256, 100, 300, 16384), (512, 512));
        assert_eq!(scratch_size(0, 0, 4000, 4000, 16384), (MAX_RENDER_PX, MAX_RENDER_PX));
        // Never above the device limit, never zero.
        assert_eq!(scratch_size(0, 0, 4000, 10, 2048), (2048, 256));
        assert_eq!(clamp_dims(0, 0, 8192), (1, 1));
        assert_eq!(clamp_dims(9000, 5, 8192), (8192, 5));
        assert_eq!(clamp_dims(5, 5, 0), (1, 1));
    }

    #[test]
    fn pools_do_not_oversubscribe() {
        for cores in [1usize, 2, 4, 8, 12, 16, 24, 32, 64] {
            let workers = cores.saturating_sub(2).max(1);
            let p = pool_sizes(cores, workers, None);
            let old = 2 * workers + workers + MAX_REFINES;
            assert!(p.work > workers, "{cores} cores: the pumps need idle helpers");
            assert!(p.refine > MAX_REFINES, "{cores} cores: refines need helpers");
            assert!(p.work + p.refine <= old.max(8), "{cores} cores: {p:?} vs {old} before");
            // The pumps' pool stays near the core count.
            assert!(p.work <= cores + cores / 4 + 2, "{cores} cores: {p:?}");
        }
        assert_eq!(pool_sizes(16, 14, Some(0)).work, 14);
        assert_eq!(pool_sizes(16, 14, None), PoolSizes { work: 17, refine: MAX_REFINES + 8 });
    }
}
