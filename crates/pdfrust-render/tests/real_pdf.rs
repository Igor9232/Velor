//! The engine against real documents from `testdata/` (via pdfrust-scene):
//! neither the whole-page preview nor scale 1 may come out blank (Vello
//! renders an overflowing scene blank, so the engine must split regions the
//! source reports as too heavy).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfrust_core::kurbo::{Affine, Rect, Size};
use pdfrust_core::vello::Scene;
use pdfrust_core::{wgpu, DocLayout, EngineConfig, PageContent, PageSource, SourceError};
use pdfrust_render::offscreen::{view_at, FrameResult, OffscreenTarget};
use pdfrust_render::readback::save_png;
use pdfrust_render::{Engine, Gpu};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Wraps a source; while `hold` is set, encoding at scales >= 0.9 blocks,
/// so only previews (and other small-scale renders) can complete.
struct Held {
    inner: Arc<dyn PageSource>,
    hold: Arc<AtomicBool>,
}

struct HeldPage {
    inner: Arc<dyn PageContent>,
    hold: Arc<AtomicBool>,
}

impl PageSource for Held {
    fn id(&self) -> u64 {
        self.inner.id()
    }
    fn page_count(&self) -> usize {
        self.inner.page_count()
    }
    fn page_size(&self, index: usize) -> Size {
        self.inner.page_size(index)
    }
    fn load_page(&self, index: usize) -> Result<Arc<dyn PageContent>, SourceError> {
        Ok(Arc::new(HeldPage { inner: self.inner.load_page(index)?, hold: self.hold.clone() }))
    }
}

impl PageContent for HeldPage {
    fn encode_region(&self, scene: &mut Scene, region: Rect, transform: Affine) {
        let scale = transform.as_coeffs()[0].hypot(transform.as_coeffs()[1]);
        while scale >= 0.9 && self.hold.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
        self.inner.encode_region(scene, region, transform);
    }
    fn fits_single_render(&self, region: Rect, transform: Affine) -> bool {
        self.inner.fits_single_render(region, transform)
    }
    // The estimates are forwarded so that the engine plans splits from the
    // real cost grid (and skips blank pieces) as it does for the plain source.
    fn preflight(&self, region: Rect, transform: Affine) -> pdfrust_core::Preflight {
        self.inner.preflight(region, transform)
    }
    fn cost_grid(&self, region: Rect, transform: Affine, cols: u32, rows: u32) -> Option<pdfrust_core::CostGrid> {
        self.inner.cost_grid(region, transform, cols, rows)
    }
    fn mapped_bytes(&self) -> usize {
        self.inner.mapped_bytes()
    }
    fn byte_size(&self) -> usize {
        self.inner.byte_size()
    }
    fn item_count(&self) -> usize {
        self.inner.item_count()
    }
}

/// Fraction of non-white pixels inside `r`.
fn ink(rgba: &[u8], w: u32, r: Rect) -> f64 {
    let h = rgba.len() as u32 / 4 / w;
    let (mut n, mut ink) = (0u64, 0u64);
    for y in r.y0.max(0.0) as u32..(r.y1 as u32).min(h) {
        for x in r.x0.max(0.0) as u32..(r.x1 as u32).min(w) {
            let p = &rgba[((y * w + x) * 4) as usize..][..3];
            n += 1;
            ink += u64::from(p.iter().any(|&c| c < 250));
        }
    }
    ink as f64 / n.max(1) as f64
}

fn check(file: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(file);
    if !path.exists() {
        eprintln!("skipping: {} not found", path.display());
        return;
    }
    let doc: Arc<dyn PageSource> = pdfrust_scene::Document::open(&path).expect("open");
    let hold = Arc::new(AtomicBool::new(true));
    let src: Arc<dyn PageSource> = Arc::new(Held { inner: doc.clone(), hold: hold.clone() });
    let layout = Arc::new(DocLayout::vertical(
        (0..src.page_count()).map(|i| src.page_size(i)),
        DocLayout::DEFAULT_GAP,
        DocLayout::DEFAULT_MARGIN,
    ));
    // One device for both tests: creating a device while another one is
    // rendering can deadlock the Vulkan driver (see tests/engine.rs `gpu`).
    static GPU: std::sync::OnceLock<Gpu> = std::sync::OnceLock::new();
    let gpu = GPU.get_or_init(|| Gpu::headless().expect("GPU")).clone();
    let config = EngineConfig { prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    engine.set_document(Some((src.clone(), layout.clone())));

    // Page 0 at scale 1, fully inside a viewport sized to it.
    let pr = layout.page_rect(0);
    let (w, h) = ((pr.width() + 24.0).ceil() as u32, (pr.height() + 24.0).ceil() as u32);
    let target = OffscreenTarget::new(&gpu, w.min(4000), h.min(4000), FORMAT);
    let view = view_at(&target, (pr.x0 - 12.0, pr.y0 - 12.0), 1.0);
    let page_px = Rect::new(12.0, 12.0, 12.0 + pr.width(), 12.0 + pr.height());
    let name = file.trim_end_matches(".pdf");

    // 1. Preview only (exact tiles held back).
    let t0 = Instant::now();
    loop {
        let FrameResult { stats, index, .. } = target.frame(&gpu, &mut engine, &view, bg);
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        if stats.missing_previews == 0 {
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(120), "{file}: preview never arrived");
        std::thread::sleep(Duration::from_millis(5));
    }
    let preview = target.read_rgba(&gpu).unwrap();
    let _ = save_png(format!("../../out/real-{name}-preview.png"), target.width, target.height, &preview);
    let ink_preview = ink(&preview, target.width, page_px);

    // 2. Scale 1.
    hold.store(false, Ordering::Relaxed);
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(180));
    assert!(done, "{file}: {stats:?}");
    let exact = target.read_rgba(&gpu).unwrap();
    let _ = save_png(format!("../../out/real-{name}-scale1.png"), target.width, target.height, &exact);
    let ink_exact = ink(&exact, target.width, page_px);
    let rs = engine.raster_stats();
    println!(
        "{file}: page {:.0}x{:.0} pt, preview ink {ink_preview:.3}, scale-1 ink {ink_exact:.3}; {} pieces for {} tiles + {} previews, GPU job max {:.2} ms",
        pr.width(),
        pr.height(),
        rs.pieces,
        rs.tiles,
        rs.previews,
        rs.gpu_ms_max
    );
    assert!(ink_exact > 0.02, "{file}: scale 1 is blank ({ink_exact})");
    assert!(ink_preview > ink_exact * 0.5, "{file}: preview is (partly) blank ({ink_preview} vs {ink_exact})");
}

#[test]
fn vectors_pdf_preview_and_scale1_not_blank() {
    check("vectors.pdf");
}

#[test]
fn poster_pdf_preview_and_scale1_not_blank() {
    check("poster.pdf");
}
