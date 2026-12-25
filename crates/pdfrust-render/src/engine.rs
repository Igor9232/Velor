use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use parking_lot::{Condvar, Mutex};
use pdfrust_core::kurbo::{Point, Rect, Vec2};
use pdfrust_core::{wgpu, DocLayout, EngineConfig, PageSource, ViewState};

use crate::compositor::{Compositor, Instance};
use crate::pipeline_cache::PersistentCache;
use crate::worker::{
    helper_main, kick, lower_thread_priority, lowest_thread_priority, pool_sizes, raster_main, start_loops, CaptureSpec,
    Done, HelperMsg, JobKey, PageBudget, Pools, PreviewPixels, RasterCtx, RasterSpec, RasterStats, RendererWish, Seed,
    Shared, Stage, Tex, TexFactory, TileKey, Wish,
};
use crate::Gpu;

/// Scale quantization: steps per octave of the tile cache key. Fine enough
/// that the quantized scale is visually identical to the requested zoom.
const SCALE_STEPS: f64 = 65536.0;
/// At most this many other-scale tile layers are drawn under a page.
const MAX_FALLBACK_SCALES: usize = 3;
/// Cap of other-scale tiles drawn per frame.
const MAX_FALLBACK_TILES: usize = 256;
/// Other-scale tiles more than this many times finer than the current scale
/// are not used as a fallback (too many quads, heavy aliasing).
const MAX_FALLBACK_RATIO: f64 = 4.0;
/// Decoded pages kept by an idle trim: at most this much, and always those
/// this near to the view (reading on needs them next).
const IDLE_PAGE_BYTES: u64 = 64 << 20;
const IDLE_PAGES_NEAR: f64 = 2.0;

/// Coarser layers rendered ahead of a zoom out, each half the scale of the
/// one before, and the most pages each covers.
const ZOOM_OUT_LAYERS: i32 = 2;
const ZOOM_OUT_PAGES: usize = 4;
/// While zooming without a known end (a pinch), the scale sharp tiles are
/// rendered at is kept until its tiles are all there or the zoom has moved
/// this far from it (in `SCALE_STEPS` units; 1.25x), so a continuous
/// gesture gets a finished sharp layer instead of a stream of abandoned ones.
const ZOOM_RELATCH_STEPS: i32 = 21_098;
/// Zooms this close (about 1 %) count as the latched scale.
const ZOOM_SAME_STEPS: i32 = 940;
/// Free textures kept per size in the pool.
const POOL_PER_SIZE: usize = 4;
/// Tile textures are rounded up to multiples of this (smaller edge tiles).
const TILE_ROUND: u32 = 64;

/// Per-frame numbers for the HUD and for frame pacing.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStats {
    /// Tiles at the exact scale needed to cover the viewport this frame.
    pub visible_tiles: u32,
    /// How many of those are not ready yet (a fallback is shown instead).
    pub missing_tiles: u32,
    /// Raster / interpretation jobs queued or in flight.
    pub pending_jobs: u32,
    /// Bytes of VRAM held by cached tile and preview textures.
    pub vram_bytes: u64,
    /// Bytes of RAM held by cached page display lists (without their
    /// file-backed part, see `mapped_cache_bytes`).
    pub page_cache_bytes: u64,
    /// Bytes of cached page content held in file-backed memory
    /// (`PageContent::mapped_bytes`), budgeted by
    /// `EngineConfig::mapped_cache_budget`.
    pub mapped_cache_bytes: u64,
    /// Duration of the most recent tile rasterization, in milliseconds.
    pub last_tile_ms: f32,
    /// True if the engine wants another frame without waiting for input
    /// (e.g. a cross-fade is running). Arrival of finished tiles is signalled
    /// through the `wake` callback instead, not through this flag.
    pub animating: bool,
    /// Visible pages that have no preview yet.
    pub missing_previews: u32,
    /// While zooming: how far the sharpest layer drawn is from the current
    /// zoom, as a ratio >= 1 (1 = drawn at its own scale), the worst of the
    /// visible pages. 0 when not zooming. A page with nothing but its
    /// preview counts with that; one without anything as 8.
    pub zoom_stretch: f32,
    /// Textured quads and draw calls recorded for this frame.
    pub quads: u32,
    pub draw_calls: u32,
    /// Visible pages whose content is still a draft waiting for or
    /// undergoing refinement (see `PageContent::is_draft`).
    pub draft_pages: u32,
    /// Visible textures (tiles, previews, other-scale fallbacks) drawn this
    /// frame that were rasterized from outdated content (a draft that has
    /// been refined since). They stay on screen until re-rendered.
    /// Seeded previews (see [`Engine::seed_preview`]) count here too.
    pub stale_tiles: u32,
    /// Visible pages whose preview is a seeded one (stored pixels, not yet
    /// replaced by a preview rasterized from the page).
    pub seeded_previews: u32,
}

/// Where the time of the last [`Engine::prepare`] went, in microseconds.
#[derive(Debug, Clone, Copy, Default)]
pub struct PrepareProfile {
    pub total_us: f32,
    /// Receiving finished tiles from the raster thread.
    pub ingest_us: f32,
    /// Draw list and wish list.
    pub build_us: f32,
    /// Handing the wish list to the background threads.
    pub publish_us: f32,
    /// Cache eviction and texture recycling.
    pub evict_us: f32,
    /// Instance buffer upload.
    pub upload_us: f32,
}

struct Doc {
    layout: Arc<DocLayout>,
    id: u64,
}

struct Cached {
    /// `None`: no content (drawn as paper, holds no VRAM).
    tex: Option<Tex>,
    /// Content revision of the page the texture was rasterized from.
    rev: u32,
    last_used: u64,
    drawn: u64,
    /// Uploaded from stored pixels, not rasterized from the page: treated as
    /// stale (drawn, but wished again and replaced by the first real result).
    seeded: bool,
}

/// Tile engine + compositor.
///
/// Lifecycle per frame, all on the UI thread and all non-blocking:
/// 1. [`Engine::prepare`] with the current view: ingests finished tiles,
///    updates the wish list for the background threads, uploads instance data.
/// 2. [`Engine::render`] inside the caller's render pass, before egui.
///
/// The caller must submit the frame recorded with `render` before the next
/// `prepare` (textures released by `prepare` may be re-rendered right away).
pub struct Engine {
    config: EngineConfig,
    /// Construction parameters kept for [`Engine::rebuild`].
    format: wgpu::TextureFormat,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// Registration with the device's loss notification.
    lost_listener: Option<u64>,
    /// The workers were stopped after a device loss.
    stopped: bool,
    gpu: Gpu,
    comp: Compositor,
    shared: Arc<Shared>,
    pool: Option<Pools>,
    raster: Option<JoinHandle<()>>,
    rx: Receiver<Done>,
    alive: Arc<(Mutex<usize>, Condvar)>,
    refine_alive: Arc<(Mutex<usize>, Condvar)>,
    doc: Option<Doc>,
    epoch: u64,
    cache: HashMap<JobKey, Cached>,
    /// Per page: tile scales present in `cache` and how many tiles each.
    scales: HashMap<u32, Vec<(i32, u32)>>,
    /// While zooming: the quantized scale sharp tiles are being rendered at
    /// ahead of the settle, and how many of its visible tiles were still
    /// missing in the last frame.
    zoom_latch: Option<i32>,
    zoom_latch_missing: u32,
    /// Render sharp tiles ahead while zooming (off with
    /// `PDFRUST_NO_ZOOM_AHEAD=1`, for comparing against stretched-only zoom).
    zoom_ahead: bool,
    frame: u64,
    last_keys: Vec<JobKey>,
    failed: HashSet<u32>,
    failed_gen: u64,
    profile: PrepareProfile,
    /// Textures waiting to go back to the pool (pool lock was busy).
    deferred: Vec<Tex>,
    /// Ingested keys not yet removed from the scheduler's `active` map.
    pending_acks: Vec<JobKey>,
    /// The last publish could not take the scheduler lock.
    publish_failed: bool,
    /// Copy of the background threads' `ContentView` as of `content_gen`.
    revs: HashMap<u32, u32>,
    drafts: HashSet<u32>,
    content_gen: u64,
    /// The copy above is known to be out of date (lock was busy).
    content_behind: bool,
    /// Pages in refine order as last published.
    last_interest: Vec<u32>,
    /// Preview keys of the current document handed to the helper thread.
    seeds_sent: HashSet<JobKey>,
    /// Captured preview pixels from the GPU helper thread.
    capture_rx: Receiver<(u64, PreviewPixels)>,
    helper: Option<JoinHandle<()>>,
    /// Active sRGB-to-monitor 3D display LUT (`size`, `size^3 * 4` RGBA8 bytes),
    /// kept so [`Engine::rebuild`] restores it on a new GPU device.
    display_lut: Option<(u32, Vec<u8>)>,
    /// The view of the last `prepare`, when the view or what it needs last
    /// changed, and whether the caches were trimmed since (idle trim, see
    /// `EngineConfig::idle_trim`).
    last_view: Option<ViewState>,
    last_activity: Instant,
    trimmed: bool,
    /// Page at the middle of the last view.
    last_center: f64,
}

/// The scale (pixels per point) exact-scale tiles are rendered at for `zoom`.
/// At rest the compositor draws pages at exactly this scale.
pub fn exact_scale(zoom: f64) -> f64 {
    scale_of(quantize(zoom))
}

fn quantize(zoom: f64) -> i32 {
    (zoom.max(1e-6).log2() * SCALE_STEPS).round() as i32
}

fn scale_of(q: i32) -> f64 {
    (q as f64 / SCALE_STEPS).exp2()
}

fn round_up(v: u32, m: u32) -> u32 {
    v.div_ceil(m) * m
}

/// VRAM of a cached entry (a blank one holds none).
fn tex_bytes(t: &Option<Tex>) -> u64 {
    t.as_ref().map_or(0, Tex::bytes)
}

/// Size of a cached entry's texture, or of the target it stands for.
fn tex_size(t: &Option<Tex>, w: &Wish) -> (u32, u32) {
    t.as_ref().map_or((w.spec.width, w.spec.height), |t| (t.width, t.height))
}

/// Target of the whole-page preview of `page`.
fn preview_spec(cfg: &EngineConfig, layout: &DocLayout, page: usize) -> RasterSpec {
    let size = layout.page_rect(page).size();
    let sp = cfg.preview_size.max(16) as f64 / size.width.max(size.height).max(1e-6);
    RasterSpec {
        width: (size.width * sp).ceil().max(1.0) as u32,
        height: (size.height * sp).ceil().max(1.0) as u32,
        scale: sp,
        origin: (0.0, 0.0),
        page_w: size.width,
        page_h: size.height,
    }
}

/// `config` with texture sizes a device with `max_dim`
/// (`max_texture_dimension_2d`) can create: tiles a multiple of
/// [`TILE_ROUND`] within the limit, previews below it (their size is rounded
/// up by a pixel at most).
fn clamp_config(mut config: EngineConfig, max_dim: u32) -> EngineConfig {
    let max_tile = (max_dim / TILE_ROUND * TILE_ROUND).max(TILE_ROUND);
    let tile = config.tile_size.max(TILE_ROUND).min(max_tile);
    if tile != config.tile_size {
        log::warn!("tile size {} adjusted to {tile} (device limit {max_dim})", config.tile_size);
        config.tile_size = tile;
    }
    let max_preview = max_dim.saturating_sub(1).max(16);
    if config.preview_size > max_preview {
        log::warn!("preview size {} adjusted to {max_preview} (device limit {max_dim})", config.preview_size);
        config.preview_size = max_preview;
    }
    config
}

/// Blank cache entries (no texture) not used for this many frames are
/// forgotten (they hold no VRAM, so eviction never picks them).
const BLANK_MAX_AGE: u64 = 4096;

impl Engine {
    /// * `target_format` – format of the render pass `render` will draw into.
    /// * `wake` – called from background threads whenever new tiles are ready
    ///   and a redraw is needed. Must be cheap and thread-safe (typically an
    ///   `EventLoopProxy` send).
    pub fn new(
        gpu: &Gpu,
        target_format: wgpu::TextureFormat,
        config: EngineConfig,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        let workers = if config.worker_threads == 0 {
            // `PDFRUST_WORKERS=<n>`: measurement override of the automatic count.
            std::env::var("PDFRUST_WORKERS")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|&n| n > 0)
                .unwrap_or_else(|| cores.saturating_sub(2).max(1))
        } else {
            config.worker_threads
        };
        let max_dim = gpu.device.limits().max_texture_dimension_2d;
        let config = clamp_config(config, max_dim);
        crate::diag::init();
        crate::memlog::mark("engine starts", Some(&gpu.device));
        let pipeline_cache = PersistentCache::open(gpu);
        let comp = Compositor::new(&gpu.device, &gpu.queue, target_format, pipeline_cache.as_ref().map(|c| &c.cache));
        crate::memlog::mark("compositor", Some(&gpu.device));
        let (tx, rx) = crossbeam_channel::unbounded();
        let budget = PageBudget { ram: config.page_cache_budget, mapped: config.mapped_cache_budget };
        let shared = Arc::new(Shared::new(workers, config.vram_budget, budget, wake.clone(), tx));
        crate::diag::register_engine(&shared);
        crate::diag::event(|| "engine created".into());
        // `workers` threads run the pump loops; a few more are left idle for
        // the page content's inner parallelism (e.g. building an image's mip
        // pyramid while encoding a tile), which only idle threads pick up
        // (see `pool_sizes`; `PDFRUST_HELPERS=<n>`: measurement override).
        let helpers = std::env::var("PDFRUST_HELPERS").ok().and_then(|v| v.parse::<usize>().ok());
        let sizes = pool_sizes(cores, workers, helpers);
        log::debug!("engine threads: {} work ({workers} pumps), {} refine, on {cores} cores", sizes.work, sizes.refine);
        let work_threads = sizes.work;
        let alive = Arc::new((Mutex::new(work_threads), Condvar::new()));
        let alive2 = alive.clone();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(work_threads)
            .thread_name(|i| format!("pdfrust-worker-{i}"))
            .start_handler(|_| lower_thread_priority())
            .exit_handler(move |_| {
                let (m, cv) = &*alive2;
                *m.lock() -= 1;
                cv.notify_all();
            })
            .panic_handler(|_| log::error!("pdfrust worker task panicked"))
            .build()
            .expect("failed to build the worker pool");
        // Refines get their own pool (see `Pools`): MAX_REFINES threads run
        // the refine loops, the others the refines' inner parallelism. On
        // drop its threads are waited for only briefly: a refine can take
        // seconds and holds nothing the engine needs (the scheduler is reset).
        let refine_threads = sizes.refine;
        let refine_alive = Arc::new((Mutex::new(refine_threads), Condvar::new()));
        let refine_alive2 = refine_alive.clone();
        let refine = rayon::ThreadPoolBuilder::new()
            .num_threads(refine_threads)
            .thread_name(|i| format!("pdfrust-refine-{i}"))
            .start_handler(|_| lowest_thread_priority())
            .exit_handler(move |_| {
                let (m, cv) = &*refine_alive2;
                *m.lock() -= 1;
                cv.notify_all();
            })
            .panic_handler(|_| log::error!("pdfrust refine task panicked"))
            .build()
            .expect("failed to build the refine pool");
        let pool = Pools { work: Arc::new(pool), refine: Arc::new(refine) };
        start_loops(&shared, &pool);
        let factory = TexFactory {
            device: gpu.device.clone(),
            layout: comp.texture_layout.clone(),
            vram: shared.vram.clone(),
            scratch: shared.scratch_vram.clone(),
            peak: shared.vram_peak.clone(),
            max_dim,
        };
        // On device loss: wake the raster thread (it stops) and the UI (its
        // next `prepare` stops the workers; the application rebuilds).
        let lost_listener = {
            let weak = Arc::downgrade(&shared);
            gpu.health.on_lost(Arc::new(move || {
                if let Some(sh) = weak.upgrade() {
                    sh.raster_cv.notify_all();
                    (sh.wake)();
                }
            }))
        };
        let (helper_tx, helper_rx) = crossbeam_channel::unbounded();
        let (px_tx, capture_rx) = crossbeam_channel::unbounded();
        let helper = {
            let (gpu, shared, factory) = (gpu.clone(), shared.clone(), factory.clone());
            std::thread::Builder::new()
                .name("pdfrust-gpu-helper".into())
                .spawn(move || helper_main(gpu, shared, factory, helper_rx, px_tx))
                .map_err(|e| log::warn!("no GPU helper thread (stored previews off): {e}"))
                .ok()
        };
        if helper.is_some() {
            *shared.helper_tx.lock() = Some(helper_tx);
        }
        let ctx = RasterCtx { shared: shared.clone(), gpu: gpu.clone(), wake: wake.clone(), factory, pipeline_cache };
        let raster = std::thread::Builder::new()
            .name("pdfrust-raster".into())
            .spawn(move || raster_main(ctx))
            .expect("failed to spawn the raster thread");
        crate::memlog::mark("engine threads", Some(&gpu.device));
        Self {
            config,
            format: target_format,
            wake,
            lost_listener: Some(lost_listener),
            stopped: false,
            gpu: gpu.clone(),
            comp,
            shared,
            pool: Some(pool),
            raster: Some(raster),
            rx,
            alive,
            refine_alive,
            doc: None,
            epoch: 0,
            cache: HashMap::new(),
            scales: HashMap::new(),
            zoom_latch: None,
            zoom_latch_missing: 0,
            zoom_ahead: std::env::var_os("PDFRUST_NO_ZOOM_AHEAD").is_none_or(|v| v != "1"),
            frame: 0,
            last_keys: Vec::new(),
            failed: HashSet::new(),
            failed_gen: 0,
            profile: PrepareProfile::default(),
            deferred: Vec::new(),
            pending_acks: Vec::new(),
            publish_failed: false,
            revs: HashMap::new(),
            drafts: HashSet::new(),
            content_gen: u64::MAX,
            content_behind: false,
            last_interest: Vec::new(),
            seeds_sent: HashSet::new(),
            capture_rx,
            helper,
            display_lut: None,
            last_view: None,
            last_activity: Instant::now(),
            trimmed: false,
            last_center: 0.0,
        }
    }

    /// Size in pixels of the whole-page preview of `page` of the current
    /// document (what [`Engine::seed_preview`] expects and what preview
    /// capture delivers). `None` without a document or for a page out of range.
    pub fn preview_size_of(&self, page: u32) -> Option<(u32, u32)> {
        let doc = self.doc.as_ref()?;
        if page as usize >= doc.layout.page_count() {
            return None;
        }
        let spec = preview_spec(&self.config, &doc.layout, page as usize);
        Some((spec.width, spec.height))
    }

    /// Read back finished whole-page previews of the current document whose
    /// page passes `filter` (called on the raster thread; keep it cheap),
    /// or stop with `None`. Only previews rasterized from a page's final
    /// content are captured (never drafts, outdated revisions, blank pages
    /// or seeded previews). The copy is asynchronous: neither the UI thread
    /// nor the raster thread waits for it; results arrive through
    /// [`Engine::take_preview_pixels`] (and a `wake`). Reset by
    /// [`Engine::set_document`].
    pub fn set_preview_capture(&mut self, filter: Option<Arc<dyn Fn(u32) -> bool + Send + Sync>>) {
        let epoch = self.epoch;
        *self.shared.capture.lock() = filter.map(|filter| CaptureSpec { epoch, filter });
    }

    /// Preview pixels captured since the last call (current document only).
    /// Never blocks.
    pub fn take_preview_pixels(&mut self) -> Vec<PreviewPixels> {
        let mut out = Vec::new();
        while let Ok((epoch, px)) = self.capture_rx.try_recv() {
            if epoch == self.epoch && self.doc.is_some() {
                out.push(px);
            }
        }
        out
    }

    /// Show stored pixels as the preview of `page` of the current document
    /// until the page's own preview is rasterized. The image must have
    /// exactly [`Engine::preview_size_of`] pixels (tightly packed RGBA8).
    /// A seeded preview is drawn like any preview in the fallback chain but
    /// counts as stale content (`FrameStats::stale_tiles`,
    /// `FrameStats::seeded_previews`): the real preview is still rendered,
    /// replaces it on arrival, and the view is not "ready" before that.
    /// Ignored (returns false) for a wrong size, an unknown page or a page
    /// that already has a preview or was seeded before. The upload happens
    /// on a helper thread (never blocks; arrives with a `wake`).
    pub fn seed_preview(&mut self, page: u32, width: u32, height: u32, rgba: Vec<u8>) -> bool {
        let Some(doc) = &self.doc else { return false };
        if self.preview_size_of(page) != Some((width, height)) || rgba.len() != width as usize * height as usize * 4 {
            return false;
        }
        let key = JobKey::Preview { doc: doc.id, page };
        if self.cache.contains_key(&key) || self.seeds_sent.contains(&key) {
            return false;
        }
        // `try_lock`: only the raster thread takes it, and only to clone the sender.
        let Some(tx) = self.shared.helper_tx.try_lock().and_then(|t| t.clone()) else { return false };
        let sent = tx.send(HelperMsg::Seed(Seed { epoch: self.epoch, key, width, height, rgba })).is_ok();
        if sent {
            self.seeds_sent.insert(key);
        }
        sent
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Cumulative counters of the background threads (cheap; takes a lock
    /// that is only ever held briefly).
    pub fn raster_stats(&self) -> RasterStats {
        let mut s = *self.shared.stats.lock();
        s.peak_vram_bytes = self.shared.vram_peak.load(Ordering::Relaxed);
        let h = self.shared.job_hist.lock();
        let total: u64 = h.iter().map(|&c| c as u64).sum();
        let mut acc = 0u64;
        for (i, &c) in h.iter().enumerate() {
            acc += c as u64;
            if total > 0 && acc * 100 >= total * 99 {
                s.gpu_ms_p99 = (i + 1) as f32 * 0.1;
                break;
            }
        }
        s
    }

    /// The colour of the paper (straight sRGB RGBA8; default white): pages
    /// without content yet and the blank parts of tiles are drawn in it, so
    /// a page in a reading mode (`pdfrust_scene::EncodeOptions::paper`) shows
    /// no white flash or fringe. Tiles already rasterized keep their colour
    /// (a reading mode also changes the content: `replace_pages`).
    pub fn set_paper(&mut self, rgba: [u8; 4]) {
        let packed = u32::from_be_bytes(rgba);
        if self.shared.paper.swap(packed, Ordering::Relaxed) != packed {
            self.comp.set_paper(&self.gpu.queue, rgba);
        }
    }

    /// The paper colour (`set_paper`).
    pub fn paper(&self) -> [u8; 4] {
        self.shared.paper.load(Ordering::Relaxed).to_be_bytes()
    }

    /// Set or clear an sRGB-to-display 3D colour lookup table (`size`,
    /// `size^3 * 4` RGBA8 bytes) applied when compositing tiles to the screen.
    pub fn set_display_lut(&mut self, lut: Option<(u32, Vec<u8>)>) {
        match &lut {
            Some((size, rgba)) if *size >= 2 && rgba.len() == (*size as usize).pow(3) * 4 => {
                self.comp.set_display_lut(&self.gpu.device, &self.gpu.queue, Some((*size, rgba)));
                self.display_lut = lut;
            }
            _ => {
                self.comp.set_display_lut(&self.gpu.device, &self.gpu.queue, None);
                self.display_lut = None;
            }
        }
    }

    /// Show a document (or none). Drops all cached tiles of the previous one.
    /// The layout must have been built from this source's page sizes.
    pub fn set_document(&mut self, document: Option<(Arc<dyn PageSource>, Arc<DocLayout>)>) {
        self.epoch += 1;
        let source = document.as_ref().map(|(s, _)| s.clone());
        self.doc = document.map(|(s, layout)| Doc { id: s.id(), layout });
        self.last_view = None;
        self.trimmed = false;
        self.last_activity = Instant::now();
        let garbage = {
            let mut s = self.shared.sched.lock();
            // The renderer is made while the first pages load (and not kept
            // without a document).
            s.renderer = if source.is_some() { RendererWish::Warm } else { RendererWish::Release };
            let g = s.reset(self.epoch, source);
            // Under the scheduler lock, so no update of the new epoch is lost.
            self.shared.publish_content(|v| *v = Default::default());
            g
        };
        if let Some(pool) = &self.pool {
            // Page display lists can be large; free them off the UI thread.
            // (Not on the work pool: all its threads run pump loops.)
            pool.refine.spawn(move || drop(garbage));
        }
        kick(&self.shared);
        self.revs.clear();
        self.drafts.clear();
        self.content_gen = u64::MAX;
        self.last_interest.clear();
        self.seeds_sent.clear();
        *self.shared.capture.lock() = None;
        let texs: Vec<Tex> = self.cache.drain().filter_map(|(_, c)| c.tex).collect();
        self.deferred.extend(texs);
        self.recycle(true);
        self.scales.clear();
        self.last_keys.clear();
        self.pending_acks.clear();
        self.publish_failed = false;
        self.failed.clear();
        // Nothing of the old document may be drawn by a `render` that is not
        // preceded by a new `prepare`.
        self.comp.begin((0, 0, 0, 0));
        self.shared.raster_cv.notify_all();
    }

    /// The shown document changed on `pages` (an edit): `source` is the same
    /// document (same page count and sizes, laid out the same) with the new
    /// content. Unlike [`Engine::set_document`] nothing else is dropped:
    /// every other page keeps its interpreted content and its tiles, and the
    /// tiles of `pages` stay on screen (as stale tiles) until they have been
    /// rasterized again from the new content, so nothing flashes. Later page
    /// loads come from `source`. Returns the old content of `pages` that was
    /// cached, for the caller to keep alive until the new content is loaded
    /// (what it shares with the new content, such as decoded images, is then
    /// not decoded again) or to drop.
    pub fn replace_pages(
        &mut self,
        source: Arc<dyn PageSource>,
        pages: &[u32],
    ) -> Vec<(u32, Arc<dyn pdfrust_core::PageContent>)> {
        if self.doc.is_none() {
            return Vec::new();
        }
        let old = {
            let mut s = self.shared.sched.lock();
            let old = s.replace_pages(source, pages);
            let revs: Vec<(u32, u32)> = pages.iter().map(|&p| (p, s.rev(p))).collect();
            self.shared.refine_pending_n.store(s.refine_pending.len(), Ordering::Relaxed);
            self.shared.publish_content(|v| {
                for (p, r) in revs {
                    v.revs.insert(p, r);
                    v.drafts.remove(&p);
                }
            });
            old
        };
        for p in pages {
            self.failed.remove(p);
        }
        kick(&self.shared);
        self.shared.raster_cv.notify_all();
        old
    }

    /// Return `self.deferred` textures to the pool (bounded), drop the excess
    /// and keep the pool within the VRAM budget. Unless `wait`, gives up when
    /// the pool lock is busy and retries on the next frame.
    fn recycle(&mut self, wait: bool) {
        let vram = self.shared.vram.load(Ordering::Relaxed);
        if self.deferred.is_empty() && vram <= self.config.vram_budget {
            return;
        }
        let mut dropped = Vec::new();
        {
            let mut pool = if wait {
                self.shared.pool.lock()
            } else {
                match self.shared.pool.try_lock() {
                    Some(p) => p,
                    None => return,
                }
            };
            for t in self.deferred.drain(..) {
                pool.put(t);
            }
            pool.trim(POOL_PER_SIZE, &mut dropped);
            if vram > self.config.vram_budget {
                pool.release(vram - self.config.vram_budget, None, &mut dropped);
            }
            self.shared.pool_free.store(pool.free_bytes, Ordering::Relaxed);
        }
        drop(dropped);
        self.shared.raster_cv.notify_all();
    }

    /// Take the finished textures. Returns whether any arrived.
    fn ingest(&mut self) -> bool {
        let mut any = false;
        while let Ok(d) = self.rx.try_recv() {
            any = true;
            if d.epoch != self.epoch || self.doc.is_none() {
                self.deferred.extend(d.tex);
                continue;
            }
            if d.seeded {
                // Stored pixels: only where nothing real has arrived yet.
                if self.cache.contains_key(&d.key) {
                    self.deferred.extend(d.tex);
                } else {
                    self.cache.insert(
                        d.key,
                        Cached { tex: d.tex, rev: 0, last_used: self.frame, drawn: 0, seeded: true },
                    );
                }
                continue;
            }
            self.pending_acks.push(d.key);
            if let Some(c) = self.cache.get_mut(&d.key) {
                // A re-render of a stale texture replaces it (as does any
                // real result a seeded preview); anything not newer than
                // what is cached is dropped.
                if d.rev > c.rev || c.seeded {
                    let old = std::mem::replace(&mut c.tex, d.tex);
                    c.rev = d.rev;
                    c.seeded = false;
                    c.last_used = self.frame;
                    self.deferred.extend(old);
                } else {
                    self.deferred.extend(d.tex);
                }
                continue;
            }
            if let JobKey::Tile(t) = d.key {
                let list = self.scales.entry(t.page).or_default();
                match list.iter_mut().find(|(s, _)| *s == t.scale) {
                    Some(e) => e.1 += 1,
                    None => list.push((t.scale, 1)),
                }
            }
            // Possibly already outdated (rasterized from a draft refined
            // meanwhile): still better than nothing, and wished again.
            self.cache.insert(d.key, Cached { tex: d.tex, rev: d.rev, last_used: self.frame, drawn: 0, seeded: false });
        }
        any
    }

    fn remove_cached(&mut self, key: &JobKey) -> Option<Option<Tex>> {
        let c = self.cache.remove(key)?;
        if let JobKey::Tile(t) = key {
            if let Some(list) = self.scales.get_mut(&t.page) {
                if let Some(i) = list.iter().position(|(s, _)| *s == t.scale) {
                    list[i].1 -= 1;
                    if list[i].1 == 0 {
                        list.swap_remove(i);
                    }
                }
                if list.is_empty() {
                    self.scales.remove(&t.page);
                }
            }
        }
        Some(c.tex)
    }

    /// Breakdown of the last `prepare` call, in microseconds.
    pub fn prepare_profile(&self) -> PrepareProfile {
        self.profile
    }

    /// Prepare the frame for `view`. Never blocks on the GPU or on workers.
    pub fn prepare(&mut self, view: &ViewState) -> FrameStats {
        let t0 = Instant::now();
        crate::diag::set(crate::diag::St::UiPrepare);
        let stats = self.prepare_inner(view, t0);
        self.profile.total_us = t0.elapsed().as_secs_f32() * 1e6;
        crate::diag::progress();
        stats
    }

    fn prepare_inner(&mut self, view: &ViewState, t0: Instant) -> FrameStats {
        let lap = |t: &mut Instant| {
            let now = Instant::now();
            let us = (now - *t).as_secs_f32() * 1e6;
            *t = now;
            us
        };
        let mut t = t0;
        self.frame += 1;
        if self.gpu.is_lost() {
            // Nothing of a lost device can be drawn or rendered: stop the
            // workers (once) and draw nothing until `rebuild`.
            if !self.stopped {
                self.stop_workers();
            }
            self.comp.begin((0, 0, 0, 0));
            while let Ok(d) = self.rx.try_recv() {
                drop(d);
            }
            return FrameStats::default();
        }
        let delivered = self.ingest();
        self.profile.ingest_us = lap(&mut t);
        let gen = self.shared.failed_gen.load(Ordering::Relaxed);
        let mut failed_behind = false;
        if gen != self.failed_gen {
            if let Some(s) = self.shared.sched.try_lock() {
                self.failed_gen = gen;
                self.failed = s.failed.clone();
            } else {
                failed_behind = true;
            }
        }
        self.sync_content();
        let (vw, vh) = view.viewport_px;
        self.comp.begin((view.viewport_origin_px.0, view.viewport_origin_px.1, vw, vh));
        let mut stats = FrameStats::default();
        let mut wishes = Vec::new();
        let mut interest = Vec::new();
        let mut center_page = 0.0;
        let mut n_visible = 0;
        let q = quantize(view.zoom);
        if self.doc.is_some() && vw > 0 && vh > 0 && view.zoom > 0.0 && view.zoom.is_finite() {
            center_page = self.build_frame(view, &mut stats, &mut wishes, &mut interest, &mut n_visible);
        }
        self.profile.build_us = lap(&mut t);

        // Publish the wish list to the background threads. Never wait for the
        // scheduler lock: if a worker holds it, retry on the next frame.
        let keys: Vec<JobKey> = wishes.iter().map(|w: &Wish| w.key).collect();
        let changed = keys != self.last_keys || interest != self.last_interest;
        stats.pending_jobs = wishes.len() as u32;
        if changed || !self.pending_acks.is_empty() || self.publish_failed {
            if let Some(mut s) = self.shared.sched.try_lock() {
                let mut freed = false;
                for k in self.pending_acks.drain(..) {
                    if s.active.get(&k) == Some(&Stage::Sent) {
                        s.active.remove(&k);
                        // Still wished (a stale texture, or a result of an
                        // older content revision): takeable again.
                        freed |= s.rank.contains_key(&k);
                    }
                }
                if changed {
                    if !keys.is_empty() && !self.shared.renderer_alive.load(Ordering::Acquire) {
                        // (After an idle trim.) Made while the tiles encode.
                        s.renderer = RendererWish::Warm;
                    }
                    s.set_wishes(wishes, n_visible);
                    s.set_interest(interest.clone());
                }
                drop(s);
                if freed && !changed {
                    kick(&self.shared);
                }
                if changed || self.publish_failed {
                    self.last_keys = keys;
                    self.last_interest = interest;
                    self.publish_failed = false;
                    kick(&self.shared);
                    self.shared.raster_cv.notify_all();
                }
            } else {
                self.publish_failed = true;
            }
        }
        self.profile.publish_us = lap(&mut t);

        self.last_center = center_page;
        self.evict(center_page, q);
        self.profile.evict_us = lap(&mut t);
        self.comp.upload(&self.gpu.device, &self.gpu.queue);
        self.profile.upload_us = lap(&mut t);

        stats.vram_bytes =
            self.shared.vram.load(Ordering::Relaxed) + self.shared.scratch_vram.load(Ordering::Relaxed);
        stats.page_cache_bytes = self.shared.page_cache_bytes.load(Ordering::Relaxed);
        stats.mapped_cache_bytes = self.shared.mapped_cache_bytes.load(Ordering::Relaxed);
        stats.last_tile_ms = f32::from_bits(self.shared.last_tile_ms.load(Ordering::Relaxed));
        stats.quads = self.comp.instance_count() as u32;
        stats.draw_calls = self.comp.draw_calls() as u32;
        // A deferred publish (scheduler lock was busy) needs another frame
        // even if no tile arrives to trigger `wake`.
        // Same when the copy of the page revisions could not be refreshed:
        // until it is, stale textures may not be recognised as such.
        // Likewise a failed page not yet copied (it would look pending).
        stats.animating = self.publish_failed || !self.deferred.is_empty() || self.content_behind || failed_behind;

        // Idle trim: nothing moved, arrived or is still wanted for a while.
        let busy = changed || delivered || stats.pending_jobs > 0 || stats.animating || self.last_view != Some(*view);
        self.last_view = Some(*view);
        let now = Instant::now();
        if busy {
            self.last_activity = now;
            self.trimmed = false;
        } else if self.idle_deadline().is_some_and(|d| now >= d) {
            self.trim();
        }
        stats
    }

    /// A document is about to be shown (it is being opened): the raster
    /// thread makes its renderer now, while the file loads, instead of
    /// with the first tile. (Without a document the engine holds none.)
    pub fn warm_up(&mut self) {
        // (Also cancels the release `set_document(None)` asked for.)
        self.shared.sched.lock().renderer = RendererWish::Warm;
        self.shared.raster_cv.notify_all();
    }

    /// When the engine wants a `prepare` without any other reason, to give
    /// back memory the current view does not use (`EngineConfig::idle_trim`):
    /// the application wakes for it like for a timer. `None`: no such wish
    /// (not configured, no document, already trimmed).
    pub fn idle_deadline(&self) -> Option<Instant> {
        let after = self.config.idle_trim?;
        (self.doc.is_some() && !self.trimmed && !self.stopped).then_some(self.last_activity + after)
    }

    /// Give back what the view of the last `prepare` does not use: cached
    /// tiles and previews it did not touch (other scales, pages away from
    /// the view), the recycled textures, and the raster thread's Vello
    /// renderer and scratch targets (made again on the next job; ~165 MB of
    /// Vello's buffers and the driver's pipelines). What the view shows or
    /// prefetches stays, so the next frame looks the same and the first
    /// scroll after a trim starts from cached tiles. Called by `prepare`
    /// after `EngineConfig::idle_trim`, and by the application when the
    /// window is minimized.
    pub fn trim(&mut self) {
        self.trimmed = true;
        if self.stopped {
            return;
        }
        let frame = self.frame;
        let old: Vec<JobKey> =
            self.cache.iter().filter(|(_, c)| c.last_used != frame && c.drawn != frame).map(|(k, _)| *k).collect();
        let mut dropped: Vec<Tex> = old.iter().filter_map(|k| self.remove_cached(k).flatten()).collect();
        let evicted = dropped.len();
        dropped.append(&mut self.deferred);
        {
            let mut pool = self.shared.pool.lock();
            pool.drain(&mut dropped);
            self.shared.pool_free.store(pool.free_bytes, Ordering::Relaxed);
        }
        let freed: u64 = dropped.iter().map(Tex::bytes).sum();
        drop(dropped);
        let pages = self.shared.trim_pages(IDLE_PAGE_BYTES, self.last_center, IDLE_PAGES_NEAR);
        self.shared.sched.lock().renderer = RendererWish::Release;
        self.shared.raster_cv.notify_all();
        log::info!(
            "memory trim: {evicted} cached textures unused by the view dropped, {:.1} MB of textures and {:.1} MB of decoded pages freed",
            freed as f64 / 1048576.0,
            pages as f64 / 1048576.0
        );
    }

    /// Set when the GPU can no longer render for this engine: its device was
    /// lost (Windows TDR, driver reset or update, sleep and resume) or its
    /// renderer could not be created. The engine then draws nothing and its
    /// workers stop (at the next [`Engine::prepare`]). The `wake` callback is
    /// called when this happens.
    ///
    /// Recovery, on the application side:
    /// 1. drop everything else created on the old device (egui renderer,
    ///    offscreen targets, the application's own textures and pipelines);
    /// 2. `let gpu = old_gpu.recreate(Some(&surface))?` (same instance, so
    ///    the window surface stays usable; configure it again with the new
    ///    device);
    /// 3. `engine.rebuild(&gpu)`: the shown document, its edits and the
    ///    preview capture filter carry over; tiles are rendered anew.
    ///
    /// If the renderer could not be created (not a loss), rebuilding on a
    /// new device may fail the same way: give up after a few attempts.
    pub fn device_lost(&self) -> Option<String> {
        if self.gpu.is_lost() {
            return Some(self.gpu.lost_reason().unwrap_or_else(|| "GPU device lost".into()));
        }
        self.shared.fatal.lock().clone()
    }

    /// Move the engine to `gpu` (a new device, after [`Engine::device_lost`]):
    /// the old background threads are stopped and joined, every GPU resource
    /// of the old device is released, and an engine with the same
    /// configuration, target format and `wake` is built on `gpu`. The current
    /// document (as of its last [`Engine::replace_pages`]) and the preview
    /// capture filter are kept; stored previews must be seeded again
    /// ([`Engine::seed_preview`]). Blocks until the old threads have ended
    /// (a page load in progress is waited for).
    pub fn rebuild(&mut self, gpu: &Gpu) {
        log::info!("engine rebuild on a new device");
        let source = self.shared.sched.lock().source.clone();
        let layout = self.doc.as_ref().map(|d| d.layout.clone());
        let capture = self.shared.capture.lock().as_ref().map(|c| c.filter.clone());
        let paper = self.paper();
        let display_lut = self.display_lut.clone();
        // Old threads first: nothing may still run on the old device while
        // the new one is in use.
        self.shutdown();
        let fresh = Engine::new(gpu, self.format, self.config.clone(), self.wake.clone());
        drop(std::mem::replace(self, fresh));
        self.set_paper(paper);
        if display_lut.is_some() {
            self.set_display_lut(display_lut);
        }
        if let (Some(source), Some(layout)) = (source, layout) {
            self.set_document(Some((source, layout)));
        }
        if capture.is_some() {
            self.set_preview_capture(capture);
        }
    }

    /// After a device loss: stop the pumps, refines and raster thread (they
    /// see `shutdown`), keep the document's source for `rebuild`.
    fn stop_workers(&mut self) {
        self.stopped = true;
        log::warn!("engine stops: {}", self.device_lost().unwrap_or_default());
        self.shared.sched.lock().shutdown = true;
        self.shared.raster_cv.notify_all();
        self.shared.work_cv.notify_all();
        self.shared.refine_cv.notify_all();
        let texs: Vec<Tex> = self.cache.drain().filter_map(|(_, c)| c.tex).collect();
        drop(texs);
        self.scales.clear();
        self.deferred.clear();
    }

    /// Refresh the copy of page revisions and draft pages if the background
    /// threads changed them. Never waits for the lock.
    fn sync_content(&mut self) {
        let gen = self.shared.content_gen.load(Ordering::Acquire);
        if gen == self.content_gen {
            self.content_behind = false;
            return;
        }
        match self.shared.content.try_lock() {
            Some(v) => {
                // Read under the lock: updates bump it while holding it.
                self.content_gen = self.shared.content_gen.load(Ordering::Acquire);
                self.revs.clone_from(&v.revs);
                self.drafts.clone_from(&v.drafts);
                self.content_behind = false;
            }
            None => self.content_behind = true,
        }
    }

    /// Build draw list and wish list. Returns the (fractional) centre page.
    fn build_frame(
        &mut self,
        view: &ViewState,
        stats: &mut FrameStats,
        wishes: &mut Vec<Wish>,
        interest: &mut Vec<u32>,
        n_visible: &mut usize,
    ) -> f64 {
        let frame = self.frame;
        let Some(doc) = &self.doc else { return 0.0 };
        let layout = doc.layout.clone();
        let doc_id = doc.id;
        let cfg = &self.config;
        let t = cfg.tile_size.max(TILE_ROUND);
        let tf = t as f64;
        let zooming = view.zooming;
        let q = quantize(view.zoom);
        let s = scale_of(q);
        let z = if zooming { view.zoom } else { s };
        let (vw, vh) = (view.viewport_px.0 as f64, view.viewport_px.1 as f64);
        let vp = Rect::new(0.0, 0.0, vw, vh);
        let vc = Point::new(vw * 0.5, vh * 0.5);
        let vis = Rect::new(view.scroll.x, view.scroll.y, view.scroll.x + vw / z, view.scroll.y + vh / z);
        let origin = |r: Rect| -> (f64, f64) {
            let x = (r.x0 - view.scroll.x) * z;
            let y = (r.y0 - view.scroll.y) * z;
            if zooming {
                (x, y)
            } else {
                (x.round(), y.round())
            }
        };
        // While zooming nothing is drawn at the exact scale (it changes every
        // frame), but sharp tiles are rendered ahead so the picture does not
        // stay a stretched one until the zoom settles: at the scale and place
        // an animation is heading to (they are the exact tiles the moment it
        // ends: no pop-in), or, for a gesture with no known end, at a scale
        // latched until its tiles are there (then at the newest zoom, and so
        // on). They are drawn as the nearest other-scale layer meanwhile.
        let latch: Option<(i32, Rect)> = if zooming && self.zoom_ahead {
            let has_target = view.zoom_target > 0.0 && (view.zoom_target / view.zoom - 1.0).abs() > 1e-6;
            let goal = quantize(if view.zoom_target > 0.0 { view.zoom_target } else { view.zoom });
            let keep = match self.zoom_latch {
                Some(l) if (l - goal).abs() <= ZOOM_SAME_STEPS => true,
                Some(l) if !has_target => self.zoom_latch_missing > 0 && (l - goal).abs() < ZOOM_RELATCH_STEPS,
                _ => false,
            };
            if !keep {
                self.zoom_latch = Some(goal);
            }
            let area = if has_target {
                let zt = view.zoom_target;
                Rect::new(
                    view.scroll_target.x,
                    view.scroll_target.y,
                    view.scroll_target.x + vw / zt,
                    view.scroll_target.y + vh / zt,
                )
            } else {
                vis
            };
            self.zoom_latch.map(|l| (l, area))
        } else {
            self.zoom_latch = None;
            None
        };
        let mut latch_missing = 0u32;
        let range = layout.pages_in(vis);
        let n_pages = layout.page_count();
        let center_page = layout.page_at(vis.center().y).unwrap_or(0) as f64;
        let budget = cfg.vram_budget as f64;
        let mut keep_bytes = 0.0;
        let revs = &self.revs;
        // Current content revision of a page: textures of older ones are stale.
        let rev_of = |page: usize| revs.get(&(page as u32)).copied().unwrap_or(0);
        // Refine order: visible pages by distance to the centre, then pages
        // of the prefetch ring.
        let mut visible_pages: Vec<(f64, u32)> = Vec::new();

        // Tile geometry of `page` at quantized scale `qs`.
        struct Grid {
            nx: u32,
            ny: u32,
            pw_px: u32,
            ph_px: u32,
        }
        let grid = |page: usize, qs: i32| -> Grid {
            let size = layout.page_rect(page).size();
            let sc = scale_of(qs);
            let pw_px = (size.width * sc).ceil().max(1.0) as u32;
            let ph_px = (size.height * sc).ceil().max(1.0) as u32;
            Grid { nx: pw_px.div_ceil(t), ny: ph_px.div_ceil(t), pw_px, ph_px }
        };
        let tile_wish = |page: usize, qs: i32, g: &Grid, tx: u32, ty: u32| -> Wish {
            let size = layout.page_rect(page).size();
            let w = round_up(g.pw_px - tx * t, TILE_ROUND).min(t);
            let h = round_up(g.ph_px - ty * t, TILE_ROUND).min(t);
            Wish {
                key: JobKey::Tile(TileKey { doc: doc_id, page: page as u32, scale: qs, x: tx, y: ty }),
                spec: RasterSpec {
                    width: w,
                    height: h,
                    scale: scale_of(qs),
                    origin: ((tx * t) as f64, (ty * t) as f64),
                    page_w: size.width,
                    page_h: size.height,
                },
            }
        };
        let preview_wish = |page: usize| -> Wish {
            Wish { key: JobKey::Preview { doc: doc_id, page: page as u32 }, spec: preview_spec(cfg, &layout, page) }
        };
        // Tile index range of a grid covering viewport-pixel `area`.
        let tile_range = |area: Rect, o: (f64, f64), sc: f64, g: &Grid| -> (u32, u32, u32, u32) {
            let k = sc / z / tf;
            let x0 = ((area.x0 - o.0) * k).floor().max(0.0) as u32;
            let y0 = ((area.y0 - o.1) * k).floor().max(0.0) as u32;
            let x1 = (((area.x1 - o.0) * k).ceil().max(0.0) as u32).min(g.nx);
            let y1 = (((area.y1 - o.1) * k).ceil().max(0.0) as u32).min(g.ny);
            (x0, y0, x1, y1)
        };
        // Destination of tile (tx, ty) of a grid at scale `sc`.
        let tile_dst = |o: (f64, f64), sc: f64, tx: u32, ty: u32, w: u32, h: u32| -> Rect {
            let k = z / sc;
            let x = (tx * t) as f64;
            let y = (ty * t) as f64;
            Rect::new(o.0 + x * k, o.1 + y * k, o.0 + (x + w as f64) * k, o.1 + (y + h as f64) * k)
        };

        let mut c1: Vec<(f64, Wish)> = Vec::new();
        let mut c2: Vec<(f64, Wish)> = Vec::new();
        let mut c3: Vec<(f64, Wish)> = Vec::new();
        let mut c4: Vec<(f64, Wish)> = Vec::new();
        let mut fallback_drawn = 0usize;
        let mut exact_present: Vec<JobKey> = Vec::new();

        for page in range.clone() {
            if self.failed.contains(&(page as u32)) {
                continue;
            }
            let pr = layout.page_rect(page);
            let o = origin(pr);
            let page_px = Rect::new(o.0, o.1, o.0 + pr.width() * z, o.1 + pr.height() * z);
            let clip = page_px.intersect(vp);
            if clip.width() <= 0.0 || clip.height() <= 0.0 {
                continue;
            }
            let g = grid(page, q);
            let (x0, y0, x1, y1) = tile_range(clip, o, s, &g);
            let rev = rev_of(page);
            visible_pages.push((page_px.center().distance(vc), page as u32));
            if self.drafts.contains(&(page as u32)) {
                stats.draft_pages += 1;
            }
            exact_present.clear();
            let mut missing = 0u32;
            // Tile index box of the missing exact tiles.
            let mut miss_box = (u32::MAX, u32::MAX, 0u32, 0u32);
            for ty in y0..y1 {
                for tx in x0..x1 {
                    let key = JobKey::Tile(TileKey { doc: doc_id, page: page as u32, scale: q, x: tx, y: ty });
                    stats.visible_tiles += 1;
                    if let Some(c) = self.cache.get(&key) {
                        // Stale: keep drawing it, and wish for a re-render
                        // like a missing tile (it replaces this one on arrival).
                        if c.rev < rev && !zooming {
                            let w = tile_wish(page, q, &g, tx, ty);
                            let d = tile_dst(o, s, tx, ty, w.spec.width, w.spec.height);
                            keep_bytes += (w.spec.width * w.spec.height * 4) as f64;
                            c2.push((d.center().distance(vc), w));
                        }
                        exact_present.push(key);
                    } else {
                        missing += 1;
                        miss_box = (miss_box.0.min(tx), miss_box.1.min(ty), miss_box.2.max(tx + 1), miss_box.3.max(ty + 1));
                        if !zooming {
                            let w = tile_wish(page, q, &g, tx, ty);
                            let d = tile_dst(o, s, tx, ty, w.spec.width, w.spec.height);
                            keep_bytes += (w.spec.width * w.spec.height * 4) as f64;
                            c2.push((d.center().distance(vc), w));
                        }
                    }
                }
            }
            stats.missing_tiles += missing;
            if let Some((ql, area)) = latch {
                let part = area.intersect(pr);
                if part.width() > 0.0 && part.height() > 0.0 {
                    let gl = grid(page, ql);
                    let sl = scale_of(ql);
                    let k = sl / tf;
                    let a0 = ((part.x0 - pr.x0) * k).floor().max(0.0) as u32;
                    let b0 = ((part.y0 - pr.y0) * k).floor().max(0.0) as u32;
                    let a1 = (((part.x1 - pr.x0) * k).ceil().max(0.0) as u32).min(gl.nx);
                    let b1 = (((part.y1 - pr.y0) * k).ceil().max(0.0) as u32).min(gl.ny);
                    let centre = area.center();
                    for ty in b0..b1 {
                        for tx in a0..a1 {
                            let key = JobKey::Tile(TileKey { doc: doc_id, page: page as u32, scale: ql, x: tx, y: ty });
                            if self.cache.get(&key).is_some_and(|c| c.rev >= rev) {
                                continue;
                            }
                            latch_missing += 1;
                            let w = tile_wish(page, ql, &gl, tx, ty);
                            // Nearest the centre of where the zoom ends first.
                            let mid = Point::new(
                                pr.x0 + ((tx * t) as f64 + w.spec.width as f64 * 0.5) / sl,
                                pr.y0 + ((ty * t) as f64 + w.spec.height as f64 * 0.5) / sl,
                            );
                            keep_bytes += (w.spec.width * w.spec.height * 4) as f64;
                            c2.push((mid.distance(centre) * z, w));
                        }
                    }
                }
            }
            let pkey = JobKey::Preview { doc: doc_id, page: page as u32 };
            if let Some(c) = self.cache.get_mut(&pkey) {
                c.last_used = frame;
                keep_bytes += tex_bytes(&c.tex) as f64;
                if c.seeded {
                    stats.seeded_previews += 1;
                }
                if c.rev < rev || c.seeded {
                    let w = preview_wish(page);
                    keep_bytes += (w.spec.width * w.spec.height * 4) as f64;
                    c1.push((page_px.center().distance(vc), w));
                }
            } else {
                stats.missing_previews += 1;
                let w = preview_wish(page);
                keep_bytes += (w.spec.width * w.spec.height * 4) as f64;
                c1.push((page_px.center().distance(vc), w));
            }

            if zooming || missing > 0 {
                // Coarse to fine: paper, preview, other scales, exact tiles.
                // At rest the lower layers only need to cover the missing
                // exact tiles (their bounding box), not the whole page.
                let under = if zooming {
                    clip
                } else {
                    let (a0, b0, a1, b1) = miss_box;
                    Rect::new(o.0 + (a0 * t) as f64, o.1 + (b0 * t) as f64, o.0 + (a1 * t) as f64, o.1 + (b1 * t) as f64)
                        .intersect(clip)
                };
                let full = Rect::new(0.0, 0.0, 1.0, 1.0);
                if let Some(inst) = Instance::clipped(page_px, full, under) {
                    self.comp.push_white(inst);
                }
                if let Some(c) = self.cache.get_mut(&pkey) {
                    c.drawn = frame;
                    if c.rev < rev || c.seeded {
                        stats.stale_tiles += 1;
                    }
                    // A blank preview is paper, already drawn.
                    if let Some(tex) = &c.tex {
                        let ps = preview_wish(page).spec;
                        let uv = Rect::new(
                            0.0,
                            0.0,
                            pr.width() * ps.scale / tex.width as f64,
                            pr.height() * ps.scale / tex.height as f64,
                        );
                        if let Some(inst) = Instance::clipped(page_px, uv, under) {
                            self.comp.push(&tex.bind_group, inst);
                        }
                    }
                }
                // The nearest other-scale layer that covers at least half of
                // what it has to (for `FrameStats::zoom_stretch`).
                let mut sharpest: Option<i32> = None;
                if let Some(list) = self.scales.get(&(page as u32)) {
                    let mut cands: Vec<i32> = list
                        .iter()
                        .map(|(sc, _)| *sc)
                        .filter(|sc| zooming || *sc != q)
                        .filter(|sc| scale_of(*sc) <= z * MAX_FALLBACK_RATIO)
                        .collect();
                    let qz = quantize(z);
                    cands.sort_by_key(|sc| (sc - qz).unsigned_abs());
                    cands.truncate(MAX_FALLBACK_SCALES);
                    for &qs in cands.iter().rev() {
                        let gs = grid(page, qs);
                        let ss = scale_of(qs);
                        let (a0, b0, a1, b1) = tile_range(under, o, ss, &gs);
                        let needed = (a1.saturating_sub(a0) * b1.saturating_sub(b0)) as usize;
                        let drawn_before = fallback_drawn;
                        for ty in b0..b1 {
                            for tx in a0..a1 {
                                if fallback_drawn >= MAX_FALLBACK_TILES {
                                    break;
                                }
                                let key =
                                    JobKey::Tile(TileKey { doc: doc_id, page: page as u32, scale: qs, x: tx, y: ty });
                                if let Some(c) = self.cache.get_mut(&key) {
                                    c.drawn = frame;
                                    c.last_used = frame;
                                    let (w, h) = tex_size(&c.tex, &tile_wish(page, qs, &gs, tx, ty));
                                    let d = tile_dst(o, ss, tx, ty, w, h);
                                    if let Some(inst) = Instance::clipped(d, Rect::new(0.0, 0.0, 1.0, 1.0), under) {
                                        match &c.tex {
                                            Some(tex) => self.comp.push(&tex.bind_group, inst),
                                            None => self.comp.push_white(inst),
                                        }
                                        fallback_drawn += 1;
                                        if c.rev < rev {
                                            stats.stale_tiles += 1;
                                        }
                                    }
                                }
                            }
                        }
                        if needed > 0 && (fallback_drawn - drawn_before) * 2 >= needed {
                            sharpest = Some(qs);
                        }
                    }
                }
                if zooming {
                    let stretch = match sharpest {
                        Some(qs) => ((qs - quantize(z)).abs() as f64 / SCALE_STEPS).exp2() as f32,
                        // Only the page preview is there.
                        None if self.cache.contains_key(&pkey) => (z / preview_wish(page).spec.scale).max(1.0) as f32,
                        None => 8.0,
                    };
                    stats.zoom_stretch = stats.zoom_stretch.max(stretch);
                }
            }
            if !zooming {
                for key in &exact_present {
                    let JobKey::Tile(tk) = key else { continue };
                    let c = self.cache.get_mut(key).unwrap();
                    c.drawn = frame;
                    c.last_used = frame;
                    keep_bytes += tex_bytes(&c.tex) as f64;
                    let (w, h) = tex_size(&c.tex, &tile_wish(page, q, &g, tk.x, tk.y));
                    let d = tile_dst(o, s, tk.x, tk.y, w, h);
                    if let Some(inst) = Instance::clipped(d, Rect::new(0.0, 0.0, 1.0, 1.0), clip) {
                        match &c.tex {
                            Some(tex) => self.comp.push(&tex.bind_group, inst),
                            None => self.comp.push_white(inst),
                        }
                        if c.rev < rev {
                            stats.stale_tiles += 1;
                        }
                    }
                }
            }
        }
        *n_visible = c1.len() + c2.len();
        self.zoom_latch_missing = latch_missing;

        visible_pages.sort_by(|a, b| a.0.total_cmp(&b.0));
        interest.extend(visible_pages.iter().map(|&(_, p)| p));
        let mut ring_pages: Vec<u32> = Vec::new();

        // Prefetch ring, biased towards the direction of travel.
        if !zooming && cfg.prefetch_screens > 0.0 {
            let ext_y = cfg.prefetch_screens as f64 * vis.height();
            let ext_x = cfg.prefetch_screens as f64 * vis.width() * 0.5;
            let bias = |v: f64, ext: f64| -> (f64, f64) {
                if v > 1.0 {
                    (ext * 0.35, ext * 1.65)
                } else if v < -1.0 {
                    (ext * 1.65, ext * 0.35)
                } else {
                    (ext, ext)
                }
            };
            let (up, down) = bias(view.velocity.y, ext_y);
            let (left, right) = bias(view.velocity.x, ext_x);
            let ring = Rect::new(vis.x0 - left, vis.y0 - up, vis.x1 + right, vis.y1 + down);
            let ring_px = Rect::new(
                (ring.x0 - view.scroll.x) * z,
                (ring.y0 - view.scroll.y) * z,
                (ring.x1 - view.scroll.x) * z,
                (ring.y1 - view.scroll.y) * z,
            );
            for page in layout.pages_in(ring) {
                if self.failed.contains(&(page as u32)) {
                    continue;
                }
                let pr = layout.page_rect(page);
                let o = origin(pr);
                let page_px = Rect::new(o.0, o.1, o.0 + pr.width() * z, o.1 + pr.height() * z);
                let area = page_px.intersect(ring_px);
                if area.width() <= 0.0 || area.height() <= 0.0 {
                    continue;
                }
                let vis_area = page_px.intersect(vp);
                if !interest.contains(&(page as u32)) && !ring_pages.contains(&(page as u32)) {
                    ring_pages.push(page as u32);
                }
                let g = grid(page, q);
                let rev = rev_of(page);
                let (x0, y0, x1, y1) = tile_range(area, o, s, &g);
                for ty in y0..y1 {
                    for tx in x0..x1 {
                        let key = JobKey::Tile(TileKey { doc: doc_id, page: page as u32, scale: q, x: tx, y: ty });
                        if let Some(c) = self.cache.get_mut(&key) {
                            if c.drawn != frame {
                                c.last_used = frame;
                                keep_bytes += tex_bytes(&c.tex) as f64;
                            }
                            if c.rev >= rev {
                                continue;
                            }
                        }
                        let w = tile_wish(page, q, &g, tx, ty);
                        let d = tile_dst(o, s, tx, ty, w.spec.width, w.spec.height);
                        if vis_area.width() > 0.0 && vis_area.height() > 0.0 && d.intersect(vis_area).area() > 0.0 {
                            continue; // already in class 2
                        }
                        let c = d.center();
                        let dx = (vp.x0 - c.x).max(c.x - vp.x1).max(0.0);
                        let dy = (vp.y0 - c.y).max(c.y - vp.y1).max(0.0);
                        let behind = (c.y < vp.y0 && view.velocity.y > 1.0) || (c.y > vp.y1 && view.velocity.y < -1.0);
                        let dist = dx.hypot(dy) * if behind { 2.5 } else { 1.0 };
                        c3.push((dist, w));
                    }
                }
            }
        }

        interest.extend(ring_pages);

        // Previews of neighbouring pages.
        let lo = range.start.saturating_sub(cfg.preview_pages);
        let hi = (range.end + cfg.preview_pages).min(n_pages);
        for page in lo..hi {
            if range.contains(&page) || self.failed.contains(&(page as u32)) {
                continue;
            }
            let pkey = JobKey::Preview { doc: doc_id, page: page as u32 };
            if let Some(c) = self.cache.get_mut(&pkey) {
                c.last_used = frame;
                keep_bytes += tex_bytes(&c.tex) as f64;
                if c.rev >= rev_of(page) && !c.seeded {
                    continue;
                }
            }
            let dist = if page < range.start { range.start - page } else { page + 1 - range.end } as f64;
            let ahead = (page >= range.end && view.velocity.y > 1.0) || (page < range.start && view.velocity.y < -1.0);
            c4.push((if ahead { dist * 0.5 } else { dist }, preview_wish(page)));
        }

        let by_dist = |a: &(f64, Wish), b: &(f64, Wish)| a.0.total_cmp(&b.0);
        c1.sort_by(by_dist);
        c2.sort_by(by_dist);
        c3.sort_by(by_dist);
        c4.sort_by(by_dist);
        wishes.extend(c1.into_iter().map(|(_, w)| w));
        wishes.extend(c2.into_iter().map(|(_, w)| w));
        // Lower classes only as far as the VRAM budget allows, interleaving
        // ring tiles and neighbour previews so neither starves the other.
        let limit = budget * 0.9;
        let mut i3 = c3.into_iter().peekable();
        let mut i4 = c4.into_iter().peekable();
        let mut n = 0usize;
        loop {
            let take3 = n % 4 != 3;
            let next = if take3 { i3.next().or_else(|| i4.next()) } else { i4.next().or_else(|| i3.next()) };
            let Some((_, w)) = next else { break };
            n += 1;
            let b = (w.spec.width * w.spec.height * 4) as f64;
            if keep_bytes + b > limit {
                continue;
            }
            keep_bytes += b;
            wishes.push(w);
        }

        // At rest, last of all: what a zoom out will uncover, at a half and a
        // quarter of the scale (each about one screen of pixels), so that a
        // fast one has more to show there than the small page previews.
        if !zooming && view.velocity.hypot() < 1.0 {
            for octave in 1..=ZOOM_OUT_LAYERS {
                let ql = q - octave * SCALE_STEPS as i32;
                let sl = scale_of(ql);
                let half = Vec2::new(vis.width(), vis.height()) * 0.5 * (octave as f64).exp2();
                let area = Rect::from_center_size(vis.center(), (half * 2.0).to_size());
                for page in layout.pages_in(area).take(ZOOM_OUT_PAGES) {
                    let pr = layout.page_rect(page);
                    let part = area.intersect(pr);
                    let gl = grid(page, ql);
                    // (The preview is as good.)
                    let small = gl.pw_px.max(gl.ph_px) as f64 <= cfg.preview_size as f64 * 1.25;
                    if small || part.width() <= 0.0 || part.height() <= 0.0 || self.failed.contains(&(page as u32)) {
                        continue;
                    }
                    let k = sl / tf;
                    let a0 = ((part.x0 - pr.x0) * k).floor().max(0.0) as u32;
                    let b0 = ((part.y0 - pr.y0) * k).floor().max(0.0) as u32;
                    let a1 = (((part.x1 - pr.x0) * k).ceil().max(0.0) as u32).min(gl.nx);
                    let b1 = (((part.y1 - pr.y0) * k).ceil().max(0.0) as u32).min(gl.ny);
                    for ty in b0..b1 {
                        for tx in a0..a1 {
                            let w = tile_wish(page, ql, &gl, tx, ty);
                            let bytes = (w.spec.width * w.spec.height * 4) as f64;
                            if let Some(c) = self.cache.get_mut(&w.key) {
                                c.last_used = frame;
                                keep_bytes += tex_bytes(&c.tex) as f64;
                                if c.rev >= rev_of(page) {
                                    continue;
                                }
                            }
                            if keep_bytes + bytes <= limit {
                                keep_bytes += bytes;
                                wishes.push(w);
                            }
                        }
                    }
                }
            }
        }
        center_page
    }

    /// Keep VRAM within budget: move least valuable cached textures not drawn
    /// this frame to the pool, preferring far pages and far scales.
    fn evict(&mut self, center_page: f64, q: i32) {
        let budget = self.config.vram_budget;
        let t = self.config.tile_size as u64;
        let reserve = t * t * 4 * 2;
        let need = self.shared.raster_need.load(Ordering::Relaxed).max(reserve);
        let vram = self.shared.vram.load(Ordering::Relaxed);
        let free = self.shared.pool_free.load(Ordering::Relaxed) + self.deferred.iter().map(Tex::bytes).sum::<u64>();
        let mut used = vram.saturating_sub(free);
        let frame = self.frame;
        if frame.is_multiple_of(256) {
            let before = self.cache.len();
            let old: Vec<JobKey> = self
                .cache
                .iter()
                .filter(|(_, c)| c.tex.is_none() && frame - c.last_used > BLANK_MAX_AGE)
                .map(|(k, _)| *k)
                .collect();
            for k in old {
                self.remove_cached(&k);
            }
            if self.cache.len() < before {
                log::trace!("forgot {} old blank tiles", before - self.cache.len());
            }
        }
        if used + need <= budget {
            self.recycle(false);
            return;
        }
        // Evict a little below the limit, so that a steady scroll does not
        // sort the whole cache on every frame.
        let target = budget.saturating_sub(budget / 32);
        let mut cands: Vec<(f64, JobKey)> = self
            .cache
            .iter()
            .filter(|(_, c)| c.drawn != frame && c.tex.is_some())
            .map(|(k, c)| {
                let age = (frame - c.last_used) as f64;
                let page_dist = (k.page() as f64 - center_page).abs();
                let score = match k {
                    JobKey::Tile(tk) => age + page_dist * 4.0 + ((tk.scale - q).abs() as f64 / SCALE_STEPS) * 60.0,
                    JobKey::Preview { .. } => (age + page_dist * 4.0) * 0.25,
                };
                (score, *k)
            })
            .collect();
        cands.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut evicted = Vec::new();
        for (_, k) in cands {
            if used + need <= target {
                break;
            }
            if let Some(Some(tex)) = self.remove_cached(&k) {
                used = used.saturating_sub(tex.bytes());
                evicted.push(tex);
            }
        }
        self.deferred.extend(evicted);
        self.recycle(false);
    }

    /// Draw page backgrounds and tiles for the view passed to the last
    /// `prepare`. Sets its own viewport/scissor to the view's viewport
    /// rectangle and does not restore them; the caller clears the target with
    /// `EngineConfig::background` beforehand and draws its UI afterwards.
    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.comp.render(pass);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Engine {
    /// Stop and join every background thread and release all textures.
    /// Idempotent (`Drop` and `rebuild`).
    fn shutdown(&mut self) {
        if let Some(id) = self.lost_listener.take() {
            self.gpu.health.remove_listener(id);
        }
        if self.raster.is_none() && self.helper.is_none() && self.pool.is_none() {
            return;
        }
        crate::diag::set(crate::diag::St::UiDrop);
        log::debug!("engine dropped: {:?}", self.raster_stats());
        // Also release the source and the page cache now: a refine may still
        // be running (it is waited for only briefly) and holds `Shared`.
        let _garbage = {
            let mut s = self.shared.sched.lock();
            s.shutdown = true;
            s.reset(self.epoch + 1, None)
        };
        self.shared.raster_cv.notify_all();
        self.shared.work_cv.notify_all();
        self.shared.refine_cv.notify_all();
        let t_drop = Instant::now();
        if let Some(h) = self.raster.take() {
            if h.join().is_err() {
                log::error!("raster thread panicked");
            }
        }
        let t_raster = t_drop.elapsed();
        // The helper thread ends once its queue closes (pending readbacks
        // are dropped unread).
        *self.shared.capture.lock() = None;
        drop(self.shared.helper_tx.lock().take());
        if let Some(h) = self.helper.take() {
            if h.join().is_err() {
                log::error!("GPU helper thread panicked");
            }
        }
        // The pools end once their loops have returned.
        drop(self.pool.take());
        let wait = |alive: &(Mutex<usize>, Condvar), limit: Duration, what: &str| {
            let (m, cv) = alive;
            let mut n = m.lock();
            let deadline = std::time::Instant::now() + limit;
            while *n > 0 {
                if cv.wait_until(&mut n, deadline).timed_out() {
                    log::warn!("{} {what} threads still busy at shutdown", *n);
                    break;
                }
            }
        };
        let t_helper = t_drop.elapsed();
        wait(&self.alive, Duration::from_secs(30), "worker");
        let t_workers = t_drop.elapsed();
        wait(&self.refine_alive, Duration::from_millis(300), "refine");
        if crate::diag::enabled() && t_drop.elapsed() > Duration::from_millis(500) {
            eprintln!(
                "slow engine drop: raster joined after {t_raster:?}, helper {t_helper:?}, workers {t_workers:?}, total {:?}",
                t_drop.elapsed()
            );
        }
        self.cache.clear();
        self.deferred.clear();
        while self.rx.try_recv().is_ok() {}
        let mut texs = Vec::new();
        self.shared.pool.lock().drain(&mut texs);
        drop(texs);
        crate::diag::set(crate::diag::St::UiIdle);
        crate::diag::event(|| "engine dropped".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_sizes_are_clamped_to_the_device() {
        let cfg = |tile, preview| EngineConfig { tile_size: tile, preview_size: preview, ..EngineConfig::default() };
        let c = clamp_config(cfg(1024, 512), 8192);
        assert_eq!((c.tile_size, c.preview_size), (1024, 512));
        let c = clamp_config(cfg(10_000, 9000), 4100);
        assert_eq!((c.tile_size, c.preview_size), (4096, 4099));
        let c = clamp_config(cfg(0, 0), 8192);
        assert_eq!(c.tile_size, TILE_ROUND);
        // A preview of the clamped size stays within the limit after rounding.
        let layout = DocLayout::vertical([pdfrust_core::kurbo::Size::new(612.0, 792.0)], 12.0, 12.0);
        let s = preview_spec(&clamp_config(cfg(1024, 9000), 4100), &layout, 0);
        assert!(s.width <= 4100 && s.height <= 4100 && s.width > 0, "{s:?}");
    }

    /// Wait (frames of `view` in between) until the raster thread has its
    /// renderer (`alive`) or not.
    fn wait_renderer(
        gpu: &Gpu,
        engine: &mut Engine,
        target: &crate::offscreen::OffscreenTarget,
        view: &ViewState,
        alive: bool,
    ) -> bool {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) {
            if engine.shared.renderer_alive.load(Ordering::Acquire) == alive {
                return true;
            }
            let bg = engine.config().background;
            let _ = target.frame(gpu, engine, view, bg);
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// No renderer without a document; after `idle_trim` without activity
    /// the textures the view does not use and the renderer are given back
    /// while the view stays complete; the next view renders again.
    #[test]
    fn renderer_is_made_on_demand_and_the_idle_trim_keeps_the_view() {
        use crate::offscreen::{view_at, OffscreenTarget};
        use crate::synthetic::{SyntheticConfig, SyntheticSource};
        let gpu = Gpu::headless().expect("this test needs a GPU");
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let config =
            EngineConfig { tile_size: 256, idle_trim: Some(Duration::from_millis(200)), ..EngineConfig::default() };
        let mut engine = Engine::new(&gpu, format, config, Arc::new(|| {}));
        let target = OffscreenTarget::new(&gpu, 640, 480, format);
        let start = view_at(&target, (0.0, 0.0), 1.0);
        // No document: no renderer, no idle deadline.
        let bg = engine.config().background;
        let _ = target.frame(&gpu, &mut engine, &start, bg);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!engine.shared.renderer_alive.load(Ordering::Acquire));
        assert!(engine.idle_deadline().is_none());

        let src = SyntheticSource::new(SyntheticConfig { page_count: 30, items_per_page: 200, ..Default::default() });
        let layout = Arc::new(src.layout());
        engine.set_document(Some((src as Arc<dyn PageSource>, layout.clone())));
        // Other scales and pages in the cache, then back to the start.
        let far = view_at(&target, (0.0, layout.page_rect(20).y0), 1.0);
        for v in [start, view_at(&target, (0.0, 0.0), 2.0), far, start] {
            let (stats, done) = target.render_until_complete(&gpu, &mut engine, &v, Duration::from_secs(30));
            assert!(done, "{stats:?}");
        }
        assert!(engine.shared.renderer_alive.load(Ordering::Acquire));
        let before = engine.shared.vram.load(Ordering::Relaxed);
        let cached = engine.cache.len();
        // Idle: a frame after the deadline trims (under load a frame may
        // still see work in flight, which counts as activity: keep drawing
        // the same view until it is idle long enough).
        let t_idle = Instant::now();
        let mut r = target.frame(&gpu, &mut engine, &start, bg);
        while !engine.trimmed && t_idle.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
            r = target.frame(&gpu, &mut engine, &start, bg);
        }
        assert!(engine.trimmed && engine.idle_deadline().is_none(), "{:?}", r.stats);
        assert!(wait_renderer(&gpu, &mut engine, &target, &start, false), "renderer kept after the idle trim");
        let after = engine.shared.vram.load(Ordering::Relaxed);
        assert!(after < before && engine.cache.len() < cached, "vram {before} -> {after}, cache {cached} -> {}", engine.cache.len());
        // The view itself is untouched: complete without rendering anything.
        let tiles = engine.raster_stats().tiles;
        let (stats, done) = target.render_until_complete(&gpu, &mut engine, &start, Duration::from_secs(5));
        assert!(done && stats.missing_tiles == 0, "{stats:?}");
        assert_eq!(engine.raster_stats().tiles, tiles);
        // A new view: renders again (with a new renderer).
        let (stats, done) = target.render_until_complete(&gpu, &mut engine, &far, Duration::from_secs(30));
        assert!(done, "{stats:?}");
        assert!(engine.shared.renderer_alive.load(Ordering::Acquire));
        assert!(!engine.trimmed && engine.idle_deadline().is_some());
        // Without a document the renderer goes.
        engine.set_document(None);
        assert!(wait_renderer(&gpu, &mut engine, &target, &start, false), "renderer kept without a document");
    }
}
