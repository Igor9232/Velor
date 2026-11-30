//! GPU integration tests of the tile engine against synthetic documents.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfrust_core::kurbo::{Affine, Rect, Size, Vec2};
use pdfrust_core::peniko::{Color, Fill};
use pdfrust_core::vello::{self, Scene};
use pdfrust_core::{wgpu, DocLayout, EngineConfig, PageContent, PageSource};
use pdfrust_render::offscreen::{view_at, FrameResult, OffscreenTarget};
use pdfrust_render::readback::{read_texture_rgba, save_png};
use pdfrust_render::synthetic::{DraftConfig, RefineOutcome, SyntheticConfig, SyntheticSource};
use pdfrust_render::{exact_scale, Engine, Gpu};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// The device of a test.
///
/// Creating or destroying a Vulkan device while other devices of the same
/// process are rendering can deadlock inside the driver (NVIDIA; every
/// thread of every device freezes, see `wait_gpu` in worker.rs and the
/// `device_race` example), which is what stalled this suite when every test
/// created (and dropped) its own device; so can several device creations at
/// once (seen once with 24 in parallel under load), and 24 devices created
/// one after the other under load took 8 s per adapter enumeration and
/// once crashed the process inside the driver. So 4 devices are created one
/// after the other before any test renders, never dropped, and handed out
/// round robin (a single device for all tests put every test's GPU work in
/// one queue, which made the timing-sensitive tests flaky under load). The
/// application only ever has one device.
/// `PDFRUST_TEST_GPU=own` creates one per test again (`=serial`: one at a
/// time) to reproduce the stall; `=shared` uses a single device.
fn gpu() -> Gpu {
    const POOL: usize = 4;
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static DEVICES: std::sync::OnceLock<Vec<Gpu>> = std::sync::OnceLock::new();
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let new = || Gpu::headless().expect("these tests need a GPU");
    let pool = |n: usize| DEVICES.get_or_init(|| (0..n).map(|_| new()).collect());
    match std::env::var("PDFRUST_TEST_GPU").as_deref() {
        Ok("own") => new(),
        Ok("serial") => {
            let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            new()
        }
        Ok("shared") => pool(1)[0].clone(),
        _ => {
            let devices = pool(POOL);
            devices[NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % devices.len()].clone()
        }
    }
}

fn doc(cfg: SyntheticConfig) -> (Arc<SyntheticSource>, Arc<DocLayout>) {
    let s = SyntheticSource::new(cfg);
    let l = Arc::new(s.layout());
    (s, l)
}

fn set(engine: &mut Engine, d: &(Arc<SyntheticSource>, Arc<DocLayout>)) {
    engine.set_document(Some((d.0.clone() as Arc<dyn PageSource>, d.1.clone())));
}

/// Render the same view directly with Vello (the reference), independent of
/// the engine. The viewport is rendered in `chunks × chunks` parts because a
/// single Vello render silently loses content once its fixed-size buffers
/// overflow (a 150k-item page comes out blank).
#[allow(clippy::too_many_arguments)]
fn reference_chunked(
    gpu: &Gpu,
    src: &SyntheticSource,
    layout: &DocLayout,
    scroll: (f64, f64),
    zoom: f64,
    (w, h): (u32, u32),
    bg: [f32; 4],
    chunks: u32,
) -> Vec<u8> {
    let s = exact_scale(zoom);
    let vis = Rect::new(scroll.0, scroll.1, scroll.0 + w as f64 / s, scroll.1 + h as f64 / s);
    let pages: Vec<_> = layout.pages_in(vis).map(|i| (i, src.build_page(i))).collect();
    let mut renderer = vello::Renderer::new(
        &gpu.device,
        vello::RendererOptions { antialiasing_support: vello::AaSupport::area_only(), ..Default::default() },
    )
    .unwrap();
    let mut out = vec![0u8; (w * h * 4) as usize];
    for cj in 0..chunks {
        for ci in 0..chunks {
            let (cx0, cx1) = (w * ci / chunks, w * (ci + 1) / chunks);
            let (cy0, cy1) = (h * cj / chunks, h * (cj + 1) / chunks);
            let (cw, ch) = (cx1 - cx0, cy1 - cy0);
            let shift = Affine::translate((-(cx0 as f64), -(cy0 as f64)));
            let mut scene = Scene::new();
            for (i, content) in &pages {
                let pr = layout.page_rect(*i);
                let ox = ((pr.x0 - scroll.0) * s).round();
                let oy = ((pr.y0 - scroll.1) * s).round();
                let page_px = Rect::new(ox, oy, ox + pr.width() * s, oy + pr.height() * s);
                scene.push_clip_layer(Fill::NonZero, shift, &page_px);
                scene.fill(Fill::NonZero, shift, Color::from_rgba8(255, 255, 255, 255), None, &page_px);
                let region = Rect::new(
                    (cx0 as f64 - ox) / s - 1.0,
                    (cy0 as f64 - oy) / s - 1.0,
                    (cx1 as f64 - ox) / s + 1.0,
                    (cy1 as f64 - oy) / s + 1.0,
                );
                content.encode_region(&mut scene, region, shift * Affine::translate((ox, oy)) * Affine::scale(s));
                scene.pop_layer();
            }
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: cw, height: ch, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let params = vello::RenderParams {
                base_color: Color::new(bg),
                width: cw,
                height: ch,
                antialiasing_method: vello::AaConfig::Area,
            };
            renderer.render_to_texture(&gpu.device, &gpu.queue, &scene, &view, &params).unwrap();
            let px = read_texture_rgba(gpu, &texture).unwrap();
            for y in 0..ch {
                let src_row = &px[(y * cw * 4) as usize..((y + 1) * cw * 4) as usize];
                let dst = (((cy0 + y) * w + cx0) * 4) as usize;
                out[dst..dst + (cw * 4) as usize].copy_from_slice(src_row);
            }
        }
    }
    out
}

/// Single-pass reference (one Vello render of the whole viewport).
fn reference(
    gpu: &Gpu,
    src: &SyntheticSource,
    layout: &DocLayout,
    scroll: (f64, f64),
    zoom: f64,
    size: (u32, u32),
    bg: [f32; 4],
) -> Vec<u8> {
    reference_chunked(gpu, src, layout, scroll, zoom, size, bg, 1)
}

/// Mask of pixels at least `margin` px away from every page edge.
fn interior_mask(layout: &DocLayout, scroll: (f64, f64), zoom: f64, (w, h): (u32, u32), margin: f64) -> Vec<bool> {
    let s = exact_scale(zoom);
    let mut edges = Vec::new();
    for pr in layout.page_rects() {
        let ox = ((pr.x0 - scroll.0) * s).round();
        let oy = ((pr.y0 - scroll.1) * s).round();
        edges.push(Rect::new(ox, oy, ox + pr.width() * s, oy + pr.height() * s));
    }
    let mut mask = vec![true; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            for r in &edges {
                let inside_outer = px > r.x0 - margin && px < r.x1 + margin && py > r.y0 - margin && py < r.y1 + margin;
                let inside_inner = px > r.x0 + margin && px < r.x1 - margin && py > r.y0 + margin && py < r.y1 - margin;
                if inside_outer && !inside_inner {
                    mask[(y * w + x) as usize] = false;
                }
            }
        }
    }
    mask
}

/// Mask of pixels within one pixel of an interior tile boundary.
fn seam_lines(layout: &DocLayout, scroll: (f64, f64), zoom: f64, tile: u32, (w, h): (u32, u32)) -> Vec<bool> {
    let s = exact_scale(zoom);
    let t = tile as f64;
    let mut mask = vec![false; (w * h) as usize];
    for pr in layout.page_rects() {
        let ox = ((pr.x0 - scroll.0) * s).round();
        let oy = ((pr.y0 - scroll.1) * s).round();
        let (x1, y1) = (ox + pr.width() * s, oy + pr.height() * s);
        for y in 0..h {
            for x in 0..w {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                if px < ox || px > x1 || py < oy || py > y1 {
                    continue;
                }
                let near = |v: f64| {
                    let r = v.rem_euclid(t);
                    (r < 1.5 || r > t - 1.5) && v > 2.0
                };
                if near(px - ox) || near(py - oy) {
                    mask[(y * w + x) as usize] = true;
                }
            }
        }
    }
    mask
}

struct Diff {
    mean: f64,
    over8: f64,
    max: u8,
}

fn diff(a: &[u8], b: &[u8], mask: Option<&[bool]>) -> Diff {
    let mut sum = 0u64;
    let mut n = 0u64;
    let mut over = 0u64;
    let mut max = 0u8;
    for (i, (pa, pb)) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).enumerate() {
        if let Some(m) = mask {
            if !m[i] {
                continue;
            }
        }
        let d = (0..3).map(|c| pa[c].abs_diff(pb[c])).max().unwrap();
        sum += d as u64;
        n += 1;
        max = max.max(d);
        if d > 8 {
            over += 1;
        }
    }
    Diff { mean: sum as f64 / n.max(1) as f64, over8: over as f64 / n.max(1) as f64, max }
}

/// Fraction of pixels inside `rect_px` that are not pure paper white.
fn ink_fraction(rgba: &[u8], w: u32, rect_px: Rect) -> f64 {
    let (mut ink, mut n) = (0u64, 0u64);
    let h = rgba.len() as u32 / 4 / w;
    for y in rect_px.y0.max(0.0) as u32..(rect_px.y1 as u32).min(h) {
        for x in rect_px.x0.max(0.0) as u32..(rect_px.x1 as u32).min(w) {
            let p = &rgba[((y * w + x) * 4) as usize..][..3];
            n += 1;
            if p != [255, 255, 255] {
                ink += 1;
            }
        }
    }
    ink as f64 / n.max(1) as f64
}

fn engine_image(
    gpu: &Gpu,
    d: &(Arc<SyntheticSource>, Arc<DocLayout>),
    tile: u32,
    scroll: (f64, f64),
    zoom: f64,
    size: (u32, u32),
) -> (Vec<u8>, pdfrust_render::FrameStats) {
    let config = EngineConfig { tile_size: tile, prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
    let mut engine = Engine::new(gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, d);
    let target = OffscreenTarget::new(gpu, size.0, size.1, FORMAT);
    let view = view_at(&target, scroll, zoom);
    let (stats, done) = target.render_until_complete(gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "engine did not finish: {stats:?}");
    (target.read_rgba(gpu).unwrap(), stats)
}

fn check_against_reference(zoom: f64, scroll: (f64, f64), tile: u32, name: &str) {
    let gpu = gpu();
    let d = doc(SyntheticConfig { page_count: 5, items_per_page: 3000, landscape_every: 3, ..Default::default() });
    let bg = EngineConfig::default().background;
    let size = (1200, 900);
    let (got, stats) = engine_image(&gpu, &d, tile, scroll, zoom, size);
    assert!(stats.visible_tiles > 4, "{stats:?}");

    // 1. Seams: small tiles vs. one tile per page. Vello's internal 16-px bins
    //    line up in both (tile edges are multiples of 16 from the page origin),
    //    so any difference would come from tiling itself.
    let (whole, ws) = engine_image(&gpu, &d, 8192, scroll, zoom, size);
    assert!(ws.visible_tiles < stats.visible_tiles);
    let dt = diff(&got, &whole, None);
    // Vello is not bit-exact under translation (up to ~14 levels on a few
    // edge pixels for a 256-px shift), so a seam is detected statistically:
    // differences must not concentrate on the tile boundary lines.
    let seams = seam_lines(&d.1, scroll, zoom, tile, size);
    let (mut band, mut band_bad, mut rest, mut rest_bad) = (0u64, 0u64, 0u64, 0u64);
    for y in 0..size.1 {
        for x in 0..size.0 {
            let i = ((y * size.0 + x) * 4) as usize;
            let d = (0..3).map(|c| got[i + c].abs_diff(whole[i + c])).max().unwrap();
            let on_seam = seams[(y * size.0 + x) as usize];
            let bad = d > 2;
            if on_seam {
                band += 1;
                band_bad += bad as u64;
            } else {
                rest += 1;
                rest_bad += bad as u64;
            }
        }
    }
    let (fb, fr) = (band_bad as f64 / band.max(1) as f64, rest_bad as f64 / rest.max(1) as f64);
    println!(
        "{name}: tiled vs whole-page mean {:.5} max {}; diff rate on seams {fb:.5} ({band} px) elsewhere {fr:.5}",
        dt.mean, dt.max
    );
    assert!(band > 1000, "no seams in view");
    assert!(fb <= (fr * 3.0).max(0.002), "tile seams visible: {fb} on seams vs {fr} elsewhere");
    assert!(dt.max <= 24 && dt.mean < 0.1, "tiled differs from whole-page: {} / {}", dt.max, dt.mean);

    // 2. Against an independent single-pass Vello render of the viewport.
    let want = reference(&gpu, &d.0, &d.1, scroll, zoom, size, bg);
    let _ = save_png(format!("../../out/test-{name}-engine.png"), size.0, size.1, &got);
    let _ = save_png(format!("../../out/test-{name}-reference.png"), size.0, size.1, &want);
    let mask = interior_mask(&d.1, scroll, zoom, size, 1.5);
    let dm = diff(&got, &want, Some(&mask));
    let da = diff(&got, &want, None);
    println!(
        "{name}: interior mean {:.4} over8 {:.5} max {}; all mean {:.4} over8 {:.5}; tiles {}",
        dm.mean, dm.over8, dm.max, da.mean, da.over8, stats.visible_tiles
    );
    // Remaining differences are Vello's antialiasing varying with the
    // alignment of its bin grid (screen vs. page origin): a few levels on
    // some edges, never structured.
    assert!(dm.mean < 0.1, "mean diff {}", dm.mean);
    assert!(dm.over8 < 0.005, "fraction of differing pixels {}", dm.over8);
    assert!(dm.max <= 48, "max diff {}", dm.max);
    assert!(da.over8 < 0.01, "page edges differ too much: {}", da.over8);
}

#[test]
fn matches_single_pass_vello_integer_zoom() {
    check_against_reference(1.5, (-40.0, 100.0), 256, "zoom1.5");
}

#[test]
fn matches_single_pass_vello_fractional_zoom() {
    check_against_reference(1.37, (-63.3, 517.7), 256, "zoom1.37");
}

#[test]
fn matches_single_pass_vello_high_zoom() {
    // One page spans many 256-px tiles.
    check_against_reference(6.3, (170.2, 341.9), 256, "zoom6.3");
}

#[test]
fn heavy_tiles_split_into_pieces_match_reference() {
    // 150k items on one page: tiles exceed the GPU job budget and are
    // rendered as several pieces copied into the tile texture.
    let gpu = gpu();
    let d = doc(SyntheticConfig {
        page_count: 2,
        items_per_page: 2000,
        heavy_pages: vec![(0, 150_000)],
        ..Default::default()
    });
    let config = EngineConfig { tile_size: 1024, prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let size = (1200, 1000);
    let (scroll, zoom) = ((-50.0, 30.0), 1.2);
    let target = OffscreenTarget::new(&gpu, size.0, size.1, FORMAT);
    let (stats, done) =
        target.render_until_complete(&gpu, &mut engine, &view_at(&target, scroll, zoom), Duration::from_secs(30));
    assert!(done, "{stats:?}");
    let rs = engine.raster_stats();
    println!("{rs:?}");
    assert!(rs.pieces > rs.tiles + rs.previews + 4, "nothing was split: {rs:?}");
    // (GPU job durations are not asserted here: tests share the GPU in
    // parallel; the bench example measures them.)
    let got = target.read_rgba(&gpu).unwrap();
    let want = reference_chunked(&gpu, &d.0, &d.1, scroll, zoom, size, bg, 8);
    let _ = save_png("../../out/test-split-engine.png", size.0, size.1, &got);
    let _ = save_png("../../out/test-split-reference.png", size.0, size.1, &want);
    let mask = interior_mask(&d.1, scroll, zoom, size, 1.5);
    let dm = diff(&got, &want, Some(&mask));
    println!("split: interior mean {:.4} over8 {:.5} max {}", dm.mean, dm.over8, dm.max);
    assert!(dm.mean < 0.3 && dm.over8 < 0.01, "split tiles differ: {} / {}", dm.mean, dm.over8);
}

#[test]
fn planned_split_from_cost_grid_matches_reference() {
    // Like the test above, but the source provides segment estimates and a
    // cost grid: the split is planned from one grid walk, and the pieces are
    // encoded in parallel.
    let gpu = gpu();
    let d = doc(SyntheticConfig {
        page_count: 2,
        items_per_page: 2000,
        heavy_pages: vec![(0, 150_000)],
        estimates: true,
        ..Default::default()
    });
    let config = EngineConfig { tile_size: 1024, prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let size = (1200, 1000);
    let (scroll, zoom) = ((-50.0, 30.0), 1.2);
    let target = OffscreenTarget::new(&gpu, size.0, size.1, FORMAT);
    let (stats, done) =
        target.render_until_complete(&gpu, &mut engine, &view_at(&target, scroll, zoom), Duration::from_secs(30));
    assert!(done, "{stats:?}");
    let rs = engine.raster_stats();
    println!("{rs:?}");
    assert!(rs.pieces > rs.tiles + rs.previews + 4, "nothing was split: {rs:?}");
    let got = target.read_rgba(&gpu).unwrap();
    let want = reference_chunked(&gpu, &d.0, &d.1, scroll, zoom, size, bg, 8);
    let _ = save_png("../../out/test-planned-engine.png", size.0, size.1, &got);
    let mask = interior_mask(&d.1, scroll, zoom, size, 1.5);
    let dm = diff(&got, &want, Some(&mask));
    println!("planned split: interior mean {:.4} over8 {:.5} max {}", dm.mean, dm.over8, dm.max);
    assert!(dm.mean < 0.3 && dm.over8 < 0.01, "planned split tiles differ: {} / {}", dm.mean, dm.over8);
}

#[test]
fn blank_tiles_get_no_texture_and_still_count_as_present() {
    let gpu = gpu();
    // 1. Empty pages: every tile and preview is blank.
    let empty = doc(SyntheticConfig { page_count: 3, items_per_page: 0, estimates: true, ..Default::default() });
    let config = EngineConfig { tile_size: 256, prefetch_screens: 0.0, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config.clone(), Arc::new(|| {}));
    set(&mut engine, &empty);
    let target = OffscreenTarget::new(&gpu, 800, 900, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 1.0);
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    let rs = engine.raster_stats();
    println!("empty pages: {stats:?}; {rs:?}");
    assert!(stats.visible_tiles > 4 && stats.missing_tiles == 0, "{stats:?}");
    assert_eq!((rs.tiles, rs.previews, rs.pieces), (0, 0, 0), "{rs:?}");
    assert!(rs.blank >= stats.visible_tiles as u64, "{rs:?}");
    assert_eq!(stats.vram_bytes, 0, "blank tiles hold VRAM: {stats:?}");
    let px = target.read_rgba(&gpu).unwrap();
    for pr in empty.1.page_rects() {
        let r = Rect::new(pr.x0 + 1.0, pr.y0 + 1.0, pr.x1.min(799.0) - 1.0, pr.y1.min(899.0) - 1.0);
        if r.width() > 0.0 && r.height() > 0.0 {
            assert_eq!(ink_fraction(&px, 800, r), 0.0, "an empty page is not paper white");
        }
    }
    drop(engine);

    // 2. A page whose margins hold no content, at a zoom where many tiles
    //    fall into them: the image still matches a direct render.
    let d = doc(SyntheticConfig { page_count: 2, items_per_page: 3000, estimates: true, ..Default::default() });
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let size = (1200, 900);
    // The right edge and bottom margin of page 0 and the top of page 1.
    let (scroll, zoom) = ((332.0, 650.0), 4.0);
    let target = OffscreenTarget::new(&gpu, size.0, size.1, FORMAT);
    let (stats, done) =
        target.render_until_complete(&gpu, &mut engine, &view_at(&target, scroll, zoom), Duration::from_secs(30));
    assert!(done, "{stats:?}");
    let rs = engine.raster_stats();
    println!("margins: {stats:?}; {rs:?}");
    assert!(rs.blank > 0 && rs.tiles > 0, "{rs:?}");
    let got = target.read_rgba(&gpu).unwrap();
    let want = reference(&gpu, &d.0, &d.1, scroll, zoom, size, bg);
    let _ = save_png("../../out/test-blank-engine.png", size.0, size.1, &got);
    let dm = diff(&got, &want, Some(&interior_mask(&d.1, scroll, zoom, size, 1.5)));
    println!("blank tiles: interior mean {:.4} over8 {:.5} max {}", dm.mean, dm.over8, dm.max);
    assert!(dm.mean < 0.1 && dm.over8 < 0.005, "blank tiles differ: {} / {}", dm.mean, dm.over8);
}

#[test]
fn prefetch_results_do_not_wake_the_ui_but_are_ingested_later() {
    let gpu = gpu();
    let d = doc(SyntheticConfig { page_count: 40, items_per_page: 1500, ..Default::default() });
    let config = EngineConfig { tile_size: 256, prefetch_screens: 1.0, preview_pages: 8, ..Default::default() };
    let bg = config.background;
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w2 = wakes.clone();
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(move || {
        w2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }));
    set(&mut engine, &d);
    let target = OffscreenTarget::new(&gpu, 1000, 700, FORMAT);
    let mut view = view_at(&target, (0.0, 2000.0), 1.0);
    // Like the app with `ControlFlow::Wait`: a frame only when woken.
    let mut frames = 0;
    let t0 = Instant::now();
    let mut seen = wakes.load(std::sync::atomic::Ordering::Relaxed);
    let stats = loop {
        let FrameResult { stats, index, .. } = target.frame(&gpu, &mut engine, &view, bg);
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        frames += 1;
        if stats.missing_tiles == 0 && stats.pending_jobs == 0 && stats.missing_previews == 0 && !stats.animating {
            break stats;
        }
        loop {
            let now = wakes.load(std::sync::atomic::Ordering::Relaxed);
            if now != seen || stats.animating {
                seen = now;
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "the UI was never woken for the last results: {stats:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let rs = engine.raster_stats();
    let results = rs.tiles + rs.previews + rs.blank;
    let w = wakes.load(std::sync::atomic::Ordering::Relaxed) as u64;
    println!("{results} results, {w} wakes, {frames} frames; {stats:?}");
    assert!(results > 30, "{rs:?}");
    assert!(w * 2 < results, "prefetch results woke the UI: {w} wakes for {results} results");
    // The prefetched ring is on screen right away after scrolling into it.
    view.scroll.y += 500.0;
    let FrameResult { stats, .. } = target.frame(&gpu, &mut engine, &view, bg);
    assert_eq!(stats.missing_tiles, 0, "prefetched tiles were not picked up: {stats:?}");
}

#[test]
fn fits_single_render_is_honoured() {
    // Light page (the GPU cost model alone would not split it), but the
    // source says any region with more than 300 items overflows Vello.
    let gpu = gpu();
    let d = doc(SyntheticConfig { page_count: 2, items_per_page: 3000, max_items_per_render: 300, ..Default::default() });
    let config = EngineConfig { tile_size: 1024, prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let size = (1000, 900);
    let (scroll, zoom) = ((-20.0, 10.0), 1.3);
    let target = OffscreenTarget::new(&gpu, size.0, size.1, FORMAT);
    let (stats, done) =
        target.render_until_complete(&gpu, &mut engine, &view_at(&target, scroll, zoom), Duration::from_secs(30));
    assert!(done, "{stats:?}");
    let rs = engine.raster_stats();
    let (calls, refused) = d.0.fits_stats();
    println!("fits_single_render: {calls} calls, {refused} false; {rs:?}");
    assert!(refused > 0 && rs.pieces > 4 * (rs.tiles + rs.previews), "regions were not split: {rs:?}");
    let got = target.read_rgba(&gpu).unwrap();
    let want = reference_chunked(&gpu, &d.0, &d.1, scroll, zoom, size, bg, 4);
    let _ = save_png("../../out/test-fits-engine.png", size.0, size.1, &got);
    let dm = diff(&got, &want, Some(&interior_mask(&d.1, scroll, zoom, size, 1.5)));
    println!("fits split: interior mean {:.4} over8 {:.5} max {}", dm.mean, dm.over8, dm.max);
    assert!(dm.mean < 0.3 && dm.over8 < 0.01, "split result differs: {} / {}", dm.mean, dm.over8);
}

#[test]
fn million_item_page_is_not_blank_as_preview_or_at_low_zoom() {
    let gpu = gpu();
    let d = doc(SyntheticConfig { page_count: 1, items_per_page: 1_000_000, ..Default::default() });
    let config = EngineConfig { tile_size: 1024, prefetch_screens: 0.0, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let target = OffscreenTarget::new(&gpu, 800, 900, FORMAT);
    // Preview: exact tiles (scale >= 0.9) are held back, the preview (0.65) is not.
    d.0.set_encode_delay(Duration::from_secs(1), 0.9);
    let view = view_at(&target, (0.0, 0.0), 1.0);
    let t0 = Instant::now();
    loop {
        let FrameResult { stats, index, .. } = target.frame(&gpu, &mut engine, &view, bg);
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        if stats.missing_previews == 0 {
            assert!(stats.missing_tiles > 0);
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(60), "preview never arrived");
        std::thread::sleep(Duration::from_millis(5));
    }
    let preview = target.read_rgba(&gpu).unwrap();
    let _ = save_png("../../out/test-1m-preview.png", 800, 900, &preview);
    // Text area of the page at zoom 1 (page origin at 12 pt).
    let ink_p = ink_fraction(&preview, 800, Rect::new(60.0, 110.0, 580.0, 740.0));
    // Low zoom: the whole page in one exact tile, far beyond one Vello render.
    d.0.set_encode_delay(Duration::ZERO, 0.0);
    let view = view_at(&target, (0.0, 0.0), 0.35);
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(60));
    assert!(done, "{stats:?}");
    let low = target.read_rgba(&gpu).unwrap();
    let _ = save_png("../../out/test-1m-zoom0.35.png", 800, 900, &low);
    let s = 0.35;
    let ink_l = ink_fraction(&low, 800, Rect::new(60.0 * s, 110.0 * s, 580.0 * s, 740.0 * s));
    let rs = engine.raster_stats();
    println!("1M items: preview ink {ink_p:.3}, zoom 0.35 ink {ink_l:.3}; {rs:?}; fits {:?}", d.0.fits_stats());
    assert!(ink_p > 0.8, "preview of the 1M-item page is (partly) blank: {ink_p}");
    assert!(ink_l > 0.8, "1M-item page at zoom 0.35 is (partly) blank: {ink_l}");
    // Consulted for every piece (the cost pre-split usually gets there first).
    assert!(d.0.fits_stats().0 >= rs.pieces as usize);
}

#[test]
fn fallback_shows_other_scales_while_exact_tiles_are_missing() {
    let gpu = gpu();
    let d = doc(SyntheticConfig { page_count: 4, items_per_page: 3000, ..Default::default() });
    let config = EngineConfig { tile_size: 256, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let target = OffscreenTarget::new(&gpu, 1000, 800, FORMAT);
    let scroll = (100.0, 200.0);
    let (_, done) = target.render_until_complete(&gpu, &mut engine, &view_at(&target, scroll, 1.0), Duration::from_secs(30));
    assert!(done);

    // Exact tiles at zoom 2 are slow to encode; zoom 1 tiles must stand in.
    d.0.set_encode_delay(Duration::from_millis(1500), 1.9);
    let view2 = view_at(&target, scroll, 2.0);
    let FrameResult { stats, index: idx, .. } = target.frame(&gpu, &mut engine, &view2, bg);
    let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None });
    assert!(stats.missing_tiles > 0 && stats.missing_tiles == stats.visible_tiles, "{stats:?}");
    let fallback = target.read_rgba(&gpu).unwrap();
    let t0 = Instant::now();
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view2, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    assert!(t0.elapsed() > Duration::from_millis(1000), "delay knob had no effect");
    let exact = target.read_rgba(&gpu).unwrap();
    let _ = save_png("../../out/test-fallback-scaled.png", 1000, 800, &fallback);
    let _ = save_png("../../out/test-fallback-exact.png", 1000, 800, &exact);
    let page = Rect::new(0.0, 0.0, 1000.0, 800.0);
    let (fi, ei) = (ink_fraction(&fallback, 1000, page), ink_fraction(&exact, 1000, page));
    let dd = diff(&fallback, &exact, None);
    println!("scaled fallback: ink {fi:.3} vs exact {ei:.3}, mean diff {:.2}", dd.mean);
    assert!(ei > 0.2);
    assert!((fi / ei - 1.0).abs() < 0.25, "fallback ink {fi} vs exact {ei}");
    assert!(dd.mean < 25.0, "fallback differs too much: {}", dd.mean);
}

#[test]
fn fallback_shows_previews_before_any_tile() {
    let gpu = gpu();
    let d = doc(SyntheticConfig { page_count: 3, items_per_page: 3000, ..Default::default() });
    // Everything but the previews (scale 512/792 = 0.65) is slow. Slow
    // enough to outlast the start of the raster thread: creating Vello's
    // pipelines took over 1.5 s on a loaded machine, and then tiles and
    // previews arrived together.
    d.0.set_encode_delay(Duration::from_millis(5000), 0.9);
    let config = EngineConfig { tile_size: 256, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let target = OffscreenTarget::new(&gpu, 900, 700, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 1.2);
    let t0 = Instant::now();
    let stats = loop {
        let FrameResult { stats, index: idx, .. } = target.frame(&gpu, &mut engine, &view, bg);
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None });
        if stats.missing_previews == 0 {
            break stats;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "previews never arrived");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(stats.missing_tiles > 0, "tiles arrived too early: {stats:?}");
    let preview = target.read_rgba(&gpu).unwrap();
    let (_, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done);
    let exact = target.read_rgba(&gpu).unwrap();
    let _ = save_png("../../out/test-preview-fallback.png", 900, 700, &preview);
    let page = Rect::new(20.0, 20.0, 700.0, 680.0);
    let (pi, ei) = (ink_fraction(&preview, 900, page), ink_fraction(&exact, 900, page));
    println!("preview fallback after {:?}: ink {pi:.3} vs exact {ei:.3}", t0.elapsed());
    assert!(ei > 0.2 && (pi / ei - 1.0).abs() < 0.3, "preview ink {pi} vs exact {ei}");
}

#[test]
fn vram_budget_is_respected_during_a_long_scroll() {
    let gpu = gpu();
    let d = doc(SyntheticConfig { page_count: 300, items_per_page: 400, ..Default::default() });
    let budget = 48 * 1024 * 1024;
    let config = EngineConfig { tile_size: 256, vram_budget: budget, preview_size: 256, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let target = OffscreenTarget::new(&gpu, 1280, 900, FORMAT);
    let mut view = view_at(&target, (0.0, 0.0), 1.5);
    let mut peak = 0;
    let v = 20_000.0; // points per second
    let dt = 1.0 / 120.0;
    for _ in 0..900 {
        view.scroll.y += v * dt;
        view.velocity = Vec2::new(0.0, v);
        let FrameResult { stats, .. } = target.frame(&gpu, &mut engine, &view, bg);
        peak = peak.max(stats.vram_bytes);
        assert!(stats.vram_bytes <= budget, "{stats:?}");
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        std::thread::sleep(Duration::from_secs_f64(dt * 0.5));
    }
    view.velocity = Vec2::ZERO;
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "did not settle after the scroll: {stats:?}");
    let rs = engine.raster_stats();
    println!("peak {} MB of {} MB; {rs:?}", peak >> 20, budget >> 20);
    assert!(rs.peak_vram_bytes <= budget, "{rs:?}");
    assert!(rs.tiles > 100, "{rs:?}");
}

#[test]
fn set_document_mid_flight_never_shows_stale_tiles() {
    let gpu = gpu();
    let a = doc(SyntheticConfig { page_count: 10, items_per_page: 4000, ..Default::default() });
    // B: empty pages of a different size; any non-white pixel inside a page is stale.
    let b = doc(SyntheticConfig {
        page_count: 6,
        items_per_page: 0,
        page_size: Size::new(400.0, 500.0),
        load_delay: Duration::from_millis(30),
        ..Default::default()
    });
    let config = EngineConfig { tile_size: 256, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    let target = OffscreenTarget::new(&gpu, 800, 800, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 1.0);
    for round in 0..4 {
        set(&mut engine, &a);
        for _ in 0..(3 + round * 7) {
            target.frame(&gpu, &mut engine, &view, bg);
            std::thread::sleep(Duration::from_millis(3));
        }
        set(&mut engine, &b);
        let t0 = Instant::now();
        let mut frames = 0;
        while t0.elapsed() < Duration::from_millis(250) {
            let FrameResult { stats, .. } = target.frame(&gpu, &mut engine, &view, bg);
            frames += 1;
            if frames % 5 == 1 {
                let px = target.read_rgba(&gpu).unwrap();
                for pr in b.1.page_rects() {
                    let r = Rect::new(pr.x0 + 1.0, pr.y0 + 1.0, pr.x1 - 1.0, pr.y1 - 1.0);
                    let ink = ink_fraction(&px, 800, r);
                    assert_eq!(ink, 0.0, "stale content after set_document (round {round}): {stats:?}");
                }
            }
        }
    }
    // Switching back to a fresh instance of A still completes.
    let a2 = doc(SyntheticConfig { page_count: 10, items_per_page: 4000, ..Default::default() });
    set(&mut engine, &a2);
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    engine.set_document(None);
    let FrameResult { stats, .. } = target.frame(&gpu, &mut engine, &view, bg);
    assert_eq!(stats.visible_tiles, 0);
}

#[test]
fn page_loads_are_deduplicated() {
    let gpu = gpu();
    let d = doc(SyntheticConfig {
        page_count: 8,
        items_per_page: 1000,
        load_delay: Duration::from_millis(80),
        ..Default::default()
    });
    let config = EngineConfig { tile_size: 256, ..Default::default() };
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let target = OffscreenTarget::new(&gpu, 1000, 1600, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 1.0);
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    // Every page has a preview (preview_pages covers all 8), each loaded once.
    assert_eq!(d.0.load_count(), 8);
    assert_eq!(engine.raster_stats().page_loads, 8);
}

#[test]
fn drop_is_clean_and_prompt() {
    let gpu = gpu();
    // Dropped while the renderer may still be initializing.
    drop(Engine::new(&gpu, FORMAT, EngineConfig::default(), Arc::new(|| {})));
    let d = doc(SyntheticConfig {
        page_count: 50,
        items_per_page: 20_000,
        load_delay: Duration::from_millis(20),
        ..Default::default()
    });
    let config = EngineConfig::default();
    let bg = config.background;
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w2 = wakes.clone();
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(move || {
        w2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }));
    set(&mut engine, &d);
    let target = OffscreenTarget::new(&gpu, 1920, 1080, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 2.0);
    let t0 = Instant::now();
    // At least 400 ms of frames, and on until the first result has arrived
    // (with 20 engines starting at once, Vello's pipeline creation alone
    // took longer than 400 ms in some runs).
    while t0.elapsed() < Duration::from_millis(400)
        || (wakes.load(std::sync::atomic::Ordering::Relaxed) == 0 && t0.elapsed() < Duration::from_secs(15))
    {
        target.frame(&gpu, &mut engine, &view, bg);
        std::thread::sleep(Duration::from_millis(4));
    }
    let t1 = Instant::now();
    drop(engine);
    let took = t1.elapsed();
    println!("drop took {took:?}, wakes {}", wakes.load(std::sync::atomic::Ordering::Relaxed));
    assert!(took < Duration::from_secs(3), "drop took {took:?}");
    assert!(wakes.load(std::sync::atomic::Ordering::Relaxed) > 0);
    // A worker that has already reported itself finished may still be
    // dropping its last locals: give the references a moment to go away
    // (seen once in three runs on a loaded machine).
    let released = Instant::now();
    while (Arc::strong_count(&wakes) > 1 || Arc::strong_count(&d.0) > 1) && released.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    // The wake closure (captured by the raster thread) has been released.
    assert_eq!(Arc::strong_count(&wakes), 1);
    // The source is no longer referenced by any engine thread.
    assert_eq!(Arc::strong_count(&d.0), 1);
}

// ------------------------------------------------------- stored previews

/// Fraction of pixels inside `rect_px` that have exactly colour `c`.
fn colour_fraction(rgba: &[u8], w: u32, rect_px: Rect, c: [u8; 3]) -> f64 {
    let (mut hit, mut n) = (0u64, 0u64);
    let h = rgba.len() as u32 / 4 / w;
    for y in rect_px.y0.max(0.0) as u32..(rect_px.y1 as u32).min(h) {
        for x in rect_px.x0.max(0.0) as u32..(rect_px.x1 as u32).min(w) {
            n += 1;
            hit += (rgba[((y * w + x) * 4) as usize..][..3] == c) as u64;
        }
    }
    hit as f64 / n.max(1) as f64
}

#[test]
fn seeded_preview_is_drawn_before_the_page_loads_and_then_replaced() {
    const SEED: [u8; 3] = [255, 0, 255];
    let gpu = gpu();
    let d = doc(SyntheticConfig {
        page_count: 2,
        items_per_page: 3000,
        load_delay: Duration::from_millis(6000),
        ..Default::default()
    });
    let config = EngineConfig { tile_size: 256, prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let (w, h) = engine.preview_size_of(0).unwrap();
    assert!(!engine.seed_preview(0, w + 1, h, vec![0; ((w + 1) * h * 4) as usize]), "wrong size accepted");
    assert!(!engine.seed_preview(9, w, h, vec![0; (w * h * 4) as usize]), "page out of range accepted");
    let px: Vec<u8> = (0..w * h).flat_map(|_| [SEED[0], SEED[1], SEED[2], 255]).collect();
    assert!(engine.seed_preview(0, w, h, px.clone()));
    assert!(!engine.seed_preview(0, w, h, px), "seeded twice");
    let target = OffscreenTarget::new(&gpu, 800, 900, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 1.0);
    let page = d.1.page_rect(0);
    let inner = Rect::new(page.x0 + 4.0, page.y0 + 4.0, page.x1.min(800.0) - 4.0, page.y1.min(900.0) - 4.0);
    // 1. Before the page has loaded: the seeded preview is on screen, as stale content.
    let t0 = Instant::now();
    let seeded_stats = loop {
        let FrameResult { stats, index, .. } = target.frame(&gpu, &mut engine, &view, bg);
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        if stats.seeded_previews > 0 {
            let img = target.read_rgba(&gpu).unwrap();
            let f = colour_fraction(&img, 800, inner, SEED);
            if f > 0.99 {
                break stats;
            }
        }
        assert!(t0.elapsed() < Duration::from_secs(5), "seeded preview not shown: {stats:?}");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(engine.raster_stats().page_loads, 0, "the page loaded before the check");
    // Counted as stale (the view is not "ready"), and as present: only the
    // unseeded page 1 (top of it visible) lacks a preview.
    assert!(seeded_stats.stale_tiles > 0 && seeded_stats.missing_previews == 1, "{seeded_stats:?}");
    // 2. Once the page is there, real content replaces it everywhere.
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    assert_eq!(stats.seeded_previews, 0, "{stats:?}");
    let img = target.read_rgba(&gpu).unwrap();
    assert_eq!(colour_fraction(&img, 800, inner, SEED), 0.0, "seeded pixels survived");
    // The preview itself (not only the tiles over it) was replaced: zoom in
    // while exact tiles at the new scale are held back, so the preview shows.
    d.0.set_encode_delay(Duration::from_millis(3000), 1.5);
    let zoomed = view_at(&target, (0.0, 0.0), 2.0);
    let FrameResult { stats, index, .. } = target.frame(&gpu, &mut engine, &zoomed, bg);
    let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
    assert!(stats.missing_tiles > 0 && stats.seeded_previews == 0, "{stats:?}");
    let img = target.read_rgba(&gpu).unwrap();
    assert_eq!(colour_fraction(&img, 800, Rect::new(0.0, 0.0, 800.0, 900.0), SEED), 0.0, "seeded preview still drawn");
}

#[test]
fn captured_preview_pixels_round_trip_into_a_new_engine() {
    let gpu = gpu();
    let cfg = SyntheticConfig { page_count: 3, items_per_page: 2000, ..Default::default() };
    let d = doc(cfg.clone());
    let config = EngineConfig { tile_size: 256, prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config.clone(), Arc::new(|| {}));
    set(&mut engine, &d);
    // Only page 0 is wanted.
    engine.set_preview_capture(Some(Arc::new(|p| p == 0)));
    let target = OffscreenTarget::new(&gpu, 800, 1700, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 1.0);
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    let t0 = Instant::now();
    let mut got = Vec::new();
    while got.is_empty() {
        target.frame(&gpu, &mut engine, &view, bg);
        got.extend(engine.take_preview_pixels());
        assert!(t0.elapsed() < Duration::from_secs(10), "no preview pixels captured");
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..20 {
        target.frame(&gpu, &mut engine, &view, bg);
        got.extend(engine.take_preview_pixels());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(got.iter().all(|p| p.page == 0), "filter ignored");
    let p = got.remove(0);
    assert_eq!(Some((p.width, p.height)), engine.preview_size_of(0));
    assert_eq!(p.rgba.len(), (p.width * p.height * 4) as usize);
    let ink = p.rgba.as_chunks::<4>().0.iter().filter(|c| c[..3] != [255, 255, 255]).count();
    assert!(ink * 20 > (p.width * p.height) as usize, "captured preview is blank");
    drop(engine);

    // A fresh engine on the same (slow to load) document shows these pixels
    // as page 0's preview before anything is loaded.
    let d2 = doc(SyntheticConfig { load_delay: Duration::from_millis(6000), ..cfg });
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d2);
    assert!(engine.seed_preview(0, p.width, p.height, p.rgba.clone()));
    let t0 = Instant::now();
    let stats = loop {
        let FrameResult { stats, index, .. } = target.frame(&gpu, &mut engine, &view, bg);
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        if stats.seeded_previews > 0 {
            break stats;
        }
        assert!(t0.elapsed() < Duration::from_secs(5), "seed not shown: {stats:?}");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(engine.raster_stats().page_loads, 0);
    let pr = d2.1.page_rect(0);
    let seeded = target.read_rgba(&gpu).unwrap();
    let page = Rect::new(pr.x0 + 20.0, pr.y0 + 20.0, pr.x1 - 20.0, pr.y1 - 20.0);
    let ink_seeded = ink_fraction(&seeded, 800, page);
    let (_, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done);
    let ink_real = ink_fraction(&target.read_rgba(&gpu).unwrap(), 800, page);
    println!("round trip: {stats:?}; ink seeded {ink_seeded:.3} vs real {ink_real:.3}");
    assert!(ink_real > 0.1 && (ink_seeded / ink_real - 1.0).abs() < 0.3, "seeded {ink_seeded} vs real {ink_real}");
}

// ------------------------------------------------------------ draft pages

const DRAFT_RGB: [u8; 3] = [128, 128, 128];
const REFINED_RGB: [u8; 3] = [200, 40, 40];

fn draft_cfg(delay_ms: u64, outcome: RefineOutcome) -> DraftConfig {
    DraftConfig {
        region: Rect::new(100.0, 150.0, 400.0, 400.0),
        draft_color: Color::from_rgba8(DRAFT_RGB[0], DRAFT_RGB[1], DRAFT_RGB[2], 255),
        refined_color: Color::from_rgba8(REFINED_RGB[0], REFINED_RGB[1], REFINED_RGB[2], 255),
        refine_delay: Duration::from_millis(delay_ms),
        outcome,
        refined_extra_bytes: 0,
    }
}

/// Target pixel of the centre of the draft region of `page`.
fn region_px(layout: &DocLayout, page: usize, region: Rect, scroll: (f64, f64), zoom: f64) -> (u32, u32) {
    let s = exact_scale(zoom);
    let pr = layout.page_rect(page);
    let ox = ((pr.x0 - scroll.0) * s).round();
    let oy = ((pr.y0 - scroll.1) * s).round();
    let c = region.center();
    ((ox + c.x * s) as u32, (oy + c.y * s) as u32)
}

fn rgb_at(rgba: &[u8], w: u32, (x, y): (u32, u32)) -> [u8; 3] {
    let i = ((y * w + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2]]
}

fn is(c: [u8; 3], want: [u8; 3]) -> bool {
    (0..3).all(|i| c[i].abs_diff(want[i]) <= 3)
}

#[test]
fn draft_is_shown_first_then_replaced_by_refined_content_without_flashing() {
    let gpu = gpu();
    let extra = 5_000_000;
    // The refine must still be running when the draft is fully on screen;
    // right after a fresh build (cold pipeline caches) that took over 1.2 s.
    // The raster thread now makes its Vello renderer when the document is
    // set (not when the engine starts), so that compile falls inside this
    // window too, alongside the other tests of this binary doing the same:
    // a first run after a rebuild once took over 4 s.
    let draft = DraftConfig { refined_extra_bytes: extra, ..draft_cfg(7000, RefineOutcome::Refined) };
    let region = draft.region;
    let d = doc(SyntheticConfig { page_count: 2, items_per_page: 2000, draft: Some(draft), ..Default::default() });
    let config = EngineConfig { tile_size: 256, prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
    let bg = config.background;
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w2 = wakes.clone();
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(move || {
        w2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }));
    set(&mut engine, &d);
    let (w, h) = (800, 600);
    let target = OffscreenTarget::new(&gpu, w, h, FORMAT);
    let scroll = (0.0, 0.0);
    let view = view_at(&target, scroll, 1.0);
    let at = region_px(&d.1, 0, region, scroll, 1.0);

    // 1. Everything rasterized from the draft, refine still running.
    let t0 = Instant::now();
    let draft_stats = loop {
        let FrameResult { stats, index, .. } = target.frame(&gpu, &mut engine, &view, bg);
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        if stats.missing_tiles == 0 && stats.pending_jobs == 0 && stats.missing_previews == 0 {
            let px = target.read_rgba(&gpu).unwrap();
            assert!(is(rgb_at(&px, w, at), DRAFT_RGB), "draft not shown: {:?}", rgb_at(&px, w, at));
            break stats;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "draft never complete: {stats:?}");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(d.0.refines_finished(), 0, "refine finished before the draft was on screen");
    assert_eq!(draft_stats.draft_pages, 1, "{draft_stats:?}");
    assert_eq!(draft_stats.stale_tiles, 0, "{draft_stats:?}");
    let draft_bytes = draft_stats.page_cache_bytes;
    let wakes_before = wakes.load(std::sync::atomic::Ordering::Relaxed);

    // 2. Slow re-rendering, so stale tiles stay on screen for a while: the
    //    region must show the draft or the refined colour, never paper.
    d.0.set_encode_delay(Duration::from_millis(250), 0.0);
    let mut max_stale = 0;
    let mut saw_refined_while_stale = false;
    let final_stats = loop {
        let FrameResult { stats, index, .. } = target.frame(&gpu, &mut engine, &view, bg);
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        let px = target.read_rgba(&gpu).unwrap();
        let c = rgb_at(&px, w, at);
        assert!(is(c, DRAFT_RGB) || is(c, REFINED_RGB), "region shows {c:?}: {stats:?}");
        max_stale = max_stale.max(stats.stale_tiles);
        if stats.stale_tiles > 0 && is(c, REFINED_RGB) {
            saw_refined_while_stale = true;
        }
        assert!(stats.missing_tiles == 0, "a stale tile went missing: {stats:?}");
        if stats.missing_tiles == 0
            && stats.pending_jobs == 0
            && stats.draft_pages == 0
            && stats.stale_tiles == 0
            && is(c, REFINED_RGB)
        {
            break stats;
        }
        assert!(t0.elapsed() < Duration::from_secs(30), "refined content never complete: {stats:?}");
        std::thread::sleep(Duration::from_millis(2));
    };
    let rs = engine.raster_stats();
    println!(
        "draft→refined: max stale {max_stale}, refined while stale {saw_refined_while_stale}, {:?}; {rs:?}",
        t0.elapsed()
    );
    assert!(max_stale > 0, "stale tiles were never drawn");
    assert!(wakes.load(std::sync::atomic::Ordering::Relaxed) > wakes_before, "no wake after the refine");
    assert_eq!(d.0.refine_count(), 1);
    assert_eq!(d.0.load_count(), 1);
    assert_eq!(rs.refines, 1);
    // The refined page replaced the draft in the page cache accounting.
    assert_eq!(final_stats.page_cache_bytes, draft_bytes + extra as u64, "{final_stats:?}");
    // No further refines.
    d.0.set_encode_delay(Duration::ZERO, 0.0);
    for _ in 0..50 {
        target.frame(&gpu, &mut engine, &view, bg);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(d.0.refine_count(), 1);
}

#[test]
fn failed_refine_keeps_the_draft_without_retrying() {
    let gpu = gpu();
    for outcome in [RefineOutcome::GiveUp, RefineOutcome::Panic] {
        let draft = draft_cfg(100, outcome);
        let region = draft.region;
        let d = doc(SyntheticConfig { page_count: 1, items_per_page: 2000, draft: Some(draft), ..Default::default() });
        let config = EngineConfig { tile_size: 256, prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
        let bg = config.background;
        let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
        set(&mut engine, &d);
        let target = OffscreenTarget::new(&gpu, 800, 600, FORMAT);
        let view = view_at(&target, (0.0, 0.0), 1.0);
        let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
        assert!(done, "{outcome:?}: {stats:?}");
        for _ in 0..60 {
            target.frame(&gpu, &mut engine, &view, bg);
            std::thread::sleep(Duration::from_millis(5));
        }
        let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(5));
        assert!(done, "{outcome:?}: {stats:?}");
        let px = target.read_rgba(&gpu).unwrap();
        let c = rgb_at(&px, 800, region_px(&d.1, 0, region, (0.0, 0.0), 1.0));
        println!("{outcome:?}: {stats:?} region {c:?}");
        assert!(is(c, DRAFT_RGB), "{outcome:?}: draft not kept: {c:?}");
        // Not marked failed (a failed page is skipped entirely).
        assert!(stats.visible_tiles > 0 && stats.missing_tiles == 0, "{outcome:?}: {stats:?}");
        assert_eq!(stats.draft_pages, 0);
        assert_eq!(d.0.refine_count(), 1, "{outcome:?}: refine retried");
        assert_eq!(d.0.load_count(), 1, "{outcome:?}: page reloaded");
        assert_eq!(engine.raster_stats().refines, 1);
    }
}

#[test]
fn set_document_while_refining_shows_only_the_new_document() {
    let gpu = gpu();
    let a = doc(SyntheticConfig {
        page_count: 4,
        items_per_page: 4000,
        draft: Some(draft_cfg(700, RefineOutcome::Refined)),
        ..Default::default()
    });
    let b = doc(SyntheticConfig {
        page_count: 6,
        items_per_page: 0,
        page_size: Size::new(400.0, 500.0),
        ..Default::default()
    });
    let config = EngineConfig { tile_size: 256, ..Default::default() };
    let bg = config.background;
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    let target = OffscreenTarget::new(&gpu, 800, 800, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 1.0);
    set(&mut engine, &a);
    let t0 = Instant::now();
    while a.0.refine_count() == 0 {
        target.frame(&gpu, &mut engine, &view, bg);
        assert!(t0.elapsed() < Duration::from_secs(10), "no refine started");
        std::thread::sleep(Duration::from_millis(2));
    }
    set(&mut engine, &b);
    let t1 = Instant::now();
    let mut frames = 0;
    while t1.elapsed() < Duration::from_millis(1500) {
        let FrameResult { stats, index, .. } = target.frame(&gpu, &mut engine, &view, bg);
        frames += 1;
        assert_eq!(stats.draft_pages, 0, "{stats:?}");
        assert_eq!(stats.stale_tiles, 0, "{stats:?}");
        if frames % 3 == 1 {
            let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
            let px = target.read_rgba(&gpu).unwrap();
            for pr in b.1.page_rects() {
                let r = Rect::new(pr.x0 + 1.0, pr.y0 + 1.0, pr.x1 - 1.0, pr.y1 - 1.0);
                assert_eq!(ink_fraction(&px, 800, r), 0.0, "old document shown: {stats:?}");
            }
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    // A's refines run to completion and their results are dropped (allow
    // for sleep overshoot when the tests run in parallel).
    let t2 = Instant::now();
    while a.0.refines_finished() < a.0.refine_count() && t2.elapsed() < Duration::from_secs(10) {
        let FrameResult { stats, .. } = target.frame(&gpu, &mut engine, &view, bg);
        assert_eq!(stats.draft_pages, 0, "{stats:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("A refines finished {} of {} ({:?} after the loop)", a.0.refines_finished(), a.0.refine_count(), t2.elapsed());
    assert!(a.0.refines_finished() >= 1 && a.0.refines_finished() == a.0.refine_count());
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    println!("after switch: {frames} frames; A refined {} times; {:?}", a.0.refine_count(), engine.raster_stats());
    drop(engine);
    assert_eq!(Arc::strong_count(&a.0), 1, "document A still referenced");
}

#[test]
fn evicted_draft_page_is_refined_again_after_reloading() {
    let gpu = gpu();
    let draft = draft_cfg(100, RefineOutcome::Refined);
    let region = draft.region;
    let d = doc(SyntheticConfig { page_count: 2, items_per_page: 2000, draft: Some(draft), ..Default::default() });
    // Room for one page only: loading one evicts the other.
    let config = EngineConfig {
        tile_size: 256,
        prefetch_screens: 0.0,
        preview_pages: 0,
        page_cache_budget: 1,
        ..Default::default()
    };
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let (w, h) = (800, 600);
    let target = OffscreenTarget::new(&gpu, w, h, FORMAT);
    let check = |engine: &mut Engine, page: usize, zoom: f64| {
        let pr = d.1.page_rect(page);
        let scroll = (0.0, pr.y0 - 10.0);
        let view = view_at(&target, scroll, zoom);
        let (stats, done) = target.render_until_complete(&gpu, engine, &view, Duration::from_secs(30));
        assert!(done, "page {page} zoom {zoom}: {stats:?}");
        let px = target.read_rgba(&gpu).unwrap();
        let c = rgb_at(&px, w, region_px(&d.1, page, region, scroll, zoom));
        assert!(is(c, REFINED_RGB), "page {page} zoom {zoom}: {c:?}");
    };
    check(&mut engine, 0, 1.0);
    assert_eq!((d.0.load_count(), d.0.refine_count()), (1, 1));
    check(&mut engine, 1, 1.0);
    assert_eq!((d.0.load_count(), d.0.refine_count()), (2, 2));
    // New tiles for page 0 need its content again: reloaded as a draft.
    check(&mut engine, 0, 1.25);
    assert_eq!((d.0.load_count(), d.0.refine_count()), (3, 3));
    assert_eq!(engine.raster_stats().refines, 3);
}

#[test]
fn at_most_two_refines_run_at_once_and_all_pages_are_refined() {
    let gpu = gpu();
    let draft = draft_cfg(250, RefineOutcome::Refined);
    let region = draft.region;
    let d = doc(SyntheticConfig { page_count: 6, items_per_page: 500, draft: Some(draft), ..Default::default() });
    let config = EngineConfig { tile_size: 256, prefetch_screens: 0.0, preview_pages: 0, ..Default::default() };
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let (w, h) = (900, 1000);
    let target = OffscreenTarget::new(&gpu, w, h, FORMAT);
    // Zoom out so that all six pages are visible.
    let zoom = 0.2;
    let view = view_at(&target, (0.0, 0.0), zoom);
    let t0 = Instant::now();
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    println!("6 drafts refined in {:?}, max concurrent {}", t0.elapsed(), d.0.max_concurrent_refines());
    assert_eq!(d.0.refine_count(), 6);
    assert_eq!(d.0.max_concurrent_refines(), 2);
    let px = target.read_rgba(&gpu).unwrap();
    for page in 0..6 {
        let c = rgb_at(&px, w, region_px(&d.1, page, region, (0.0, 0.0), zoom));
        assert!(is(c, REFINED_RGB), "page {page}: {c:?}");
    }
}

/// A synthetic document in which page `page` comes from another source (an
/// edit of that page).
struct OnePageEdited {
    inner: Arc<SyntheticSource>,
    alt: Arc<SyntheticSource>,
    page: usize,
}

impl PageSource for OnePageEdited {
    fn id(&self) -> u64 {
        u64::MAX - 7
    }
    fn page_count(&self) -> usize {
        self.inner.page_count()
    }
    fn page_size(&self, index: usize) -> Size {
        self.inner.page_size(index)
    }
    fn load_page(&self, index: usize) -> Result<Arc<dyn PageContent>, pdfrust_core::SourceError> {
        if index == self.page {
            self.alt.load_page(index)
        } else {
            self.inner.load_page(index)
        }
    }
}

#[test]
fn replacing_a_page_redraws_only_that_page() {
    let gpu = gpu();
    let cfg = SyntheticConfig { page_count: 3, items_per_page: 400, ..Default::default() };
    let d = doc(cfg.clone());
    let alt = SyntheticSource::new(SyntheticConfig { seed: cfg.seed ^ 0x5555, ..cfg.clone() });
    let config = EngineConfig { tile_size: 256, ..Default::default() };
    let mut engine = Engine::new(&gpu, FORMAT, config.clone(), Arc::new(|| {}));
    set(&mut engine, &d);
    // All three pages in view.
    let target = OffscreenTarget::new(&gpu, 700, 2400, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 0.5);
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    let before = target.read_rgba(&gpu).unwrap();
    let loads = d.0.load_count();
    let tiles = engine.raster_stats().tiles;

    let edited: Arc<dyn PageSource> = Arc::new(OnePageEdited { inner: d.0.clone(), alt: alt.clone(), page: 1 });
    let old = engine.replace_pages(edited.clone(), &[1]);
    assert_eq!(old.len(), 1, "the old content of page 2 is handed back");
    assert_eq!(old[0].0, 1);
    // Right after the replacement the old tiles are still drawn (stale).
    let first = target.frame(&gpu, &mut engine, &view, EngineConfig::default().background);
    assert_eq!(first.stats.missing_tiles, 0, "nothing goes blank: {:?}", first.stats);
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    assert_eq!(d.0.load_count(), loads, "no other page is interpreted again");
    assert_eq!(alt.load_count(), 1, "the edited page is loaded once");
    let redrawn = engine.raster_stats().tiles - tiles;
    let after = target.read_rgba(&gpu).unwrap();

    // The same view of a fresh engine on the edited document.
    let mut fresh = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    fresh.set_document(Some((edited, d.1.clone())));
    let (stats, done) = target.render_until_complete(&gpu, &mut fresh, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    let reference = target.read_rgba(&gpu).unwrap();
    assert!(diff(&after, &reference, None).max <= 2, "the replaced page shows the new content");
    assert!(diff(&before, &after, None).max > 8, "page 2 changed");
    let total = engine.raster_stats().tiles;
    assert!(redrawn > 0 && redrawn < total / 2, "only page 2's tiles are rasterized again ({redrawn} of {total})");
    // Rows of pages 1 and 3 are untouched.
    let page_rows = |p: usize| {
        let r = d.1.page_rect(p);
        ((r.y0 * 0.5) as usize + 1, (r.y1 * 0.5) as usize - 1)
    };
    for p in [0, 2] {
        let (y0, y1) = page_rows(p);
        let span = |img: &[u8]| img[y0 * 700 * 4..y1 * 700 * 4].to_vec();
        assert_eq!(span(&before), span(&after), "page {} is not redrawn", p + 1);
    }
}

#[test]
fn device_loss_stops_the_engine_and_rebuild_recovers() {
    let base = gpu();
    // The same device, but a loss marked on it affects only this test.
    let dying = base.with_separate_health();
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = wakes.clone();
    let cfg = SyntheticConfig { page_count: 3, items_per_page: 300, ..Default::default() };
    let d = doc(cfg);
    let config = EngineConfig { tile_size: 256, ..Default::default() };
    let mut engine = Engine::new(&dying, FORMAT, config, Arc::new(move || {
        w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    set(&mut engine, &d);
    let target = OffscreenTarget::new(&base, 600, 800, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 0.5);
    let (stats, done) = target.render_until_complete(&dying, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "{stats:?}");
    assert!(engine.device_lost().is_none());
    let before = target.read_rgba(&base).unwrap();

    let w0 = wakes.load(std::sync::atomic::Ordering::SeqCst);
    dying.mark_lost("simulated TDR");
    assert!(wakes.load(std::sync::atomic::Ordering::SeqCst) > w0, "the UI is woken on loss");
    assert!(engine.device_lost().is_some_and(|r| r.contains("simulated TDR")));
    // Nothing of the lost device is drawn; prepare does not block.
    let t0 = Instant::now();
    let stats = engine.prepare(&view);
    assert_eq!(stats.quads, 0, "{stats:?}");
    assert!(t0.elapsed() < Duration::from_secs(1));

    // Rebuild on a working device: the document carries over.
    let fresh = gpu();
    engine.rebuild(&fresh);
    assert!(engine.device_lost().is_none());
    let target = OffscreenTarget::new(&fresh, 600, 800, FORMAT);
    let (stats, done) = target.render_until_complete(&fresh, &mut engine, &view, Duration::from_secs(30));
    assert!(done, "after rebuild: {stats:?}");
    let after = target.read_rgba(&fresh).unwrap();
    assert!(diff(&before, &after, None).max <= 2, "the same view renders the same after the rebuild");
}

#[test]
fn tiny_vram_budget_does_not_livelock() {
    // Budget far below what one screen of tiles needs: everything visible
    // is drawn every frame (never evictable), so the raster thread must
    // allocate over the budget after a bounded wait instead of waiting for
    // room forever.
    let gpu = gpu();
    let cfg = SyntheticConfig { page_count: 2, items_per_page: 300, ..Default::default() };
    let d = doc(cfg);
    let config = EngineConfig { tile_size: 256, vram_budget: 1 << 20, ..Default::default() };
    let mut engine = Engine::new(&gpu, FORMAT, config, Arc::new(|| {}));
    set(&mut engine, &d);
    let target = OffscreenTarget::new(&gpu, 800, 1000, FORMAT);
    let view = view_at(&target, (0.0, 0.0), 1.5);
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(60));
    assert!(done, "{stats:?}");
    assert!(engine.raster_stats().over_budget > 0, "{:?}", engine.raster_stats());
}
