//! Scroll / zoom benchmark of the tile engine on a heavy synthetic document.
//!
//! cargo run --release -p pdfrust-render --example bench -- [options]
//!   --pages N (500)  --items N (20000)  --heavy P:N (250:1000000)
//!   --size WxH (2560x1440)  --hz F (144)  --zoom Z (1.5)  --tile N (1024)
//!   --delay MS (0, load_page delay)
//!
//! Frames are paced at `--hz`; after each submit the frame two submissions
//! earlier is waited for (like a swapchain with two frames in flight). Only
//! `prepare` + `render` are timed as UI-thread CPU time.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfrust_core::kurbo::{Point, Vec2};
use pdfrust_core::{wgpu, EngineConfig, PageSource, ViewState};
use pdfrust_render::offscreen::OffscreenTarget;
use pdfrust_render::synthetic::{SyntheticConfig, SyntheticSource};
use pdfrust_render::{Engine, FrameStats, Gpu, RasterStats};

struct Phase {
    name: &'static str,
    cpu_us: Vec<f64>,
    submit_us: Vec<f64>,
    missing_frames: u32,
    blank_frames: u32,
    max_missing: u32,
    raster_before: RasterStats,
    raster_after: RasterStats,
    peak_vram: u64,
    peak_pages: u64,
    wall: Duration,
}

fn pct(v: &[f64], p: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    s[((s.len() as f64 - 1.0) * p).round() as usize]
}

struct Bench {
    gpu: Gpu,
    engine: Engine,
    target: OffscreenTarget,
    frame_dt: Duration,
    inflight: std::collections::VecDeque<wgpu::SubmissionIndex>,
    next_deadline: Instant,
    all_cpu: Vec<f64>,
    slow_logged: u32,
}

impl Bench {
    fn frame(&mut self, view: &ViewState, phase: &mut Phase) -> FrameStats {
        let bg = self.engine.config().background;
        let r = self.target.frame(&self.gpu, &mut self.engine, view, bg);
        let (stats, idx) = (r.stats, r.index);
        let us = (r.prepare + r.render).as_secs_f64() * 1e6;
        phase.submit_us.push(r.submit.as_secs_f64() * 1e6);
        if us > 1000.0 && self.slow_logged < 25 {
            self.slow_logged += 1;
            let p = self.engine.prepare_profile();
            println!("  slow frame in {}: {us:.0} us, prepare {p:?}", phase.name);
        }
        phase.cpu_us.push(us);
        self.all_cpu.push(us);
        if stats.missing_tiles > 0 {
            phase.missing_frames += 1;
        }
        if stats.missing_previews > 0 && stats.missing_tiles > 0 {
            phase.blank_frames += 1;
        }
        phase.max_missing = phase.max_missing.max(stats.missing_tiles);
        phase.peak_vram = phase.peak_vram.max(stats.vram_bytes);
        phase.peak_pages = phase.peak_pages.max(stats.page_cache_bytes);
        let _ = self.gpu.device.poll(wgpu::PollType::Poll);
        self.inflight.push_back(idx);
        while self.inflight.len() > 2 {
            let old = self.inflight.pop_front().unwrap();
            let _ = self.gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(old), timeout: None });
        }
        let now = Instant::now();
        if self.next_deadline > now {
            std::thread::sleep(self.next_deadline - now);
            self.next_deadline += self.frame_dt;
        } else {
            self.next_deadline = now + self.frame_dt;
        }
        stats
    }

    fn phase(&self, name: &'static str) -> Phase {
        Phase {
            name,
            cpu_us: Vec::new(),
            submit_us: Vec::new(),
            missing_frames: 0,
            blank_frames: 0,
            max_missing: 0,
            raster_before: self.engine.raster_stats(),
            raster_after: RasterStats::default(),
            peak_vram: 0,
            peak_pages: 0,
            wall: Duration::ZERO,
        }
    }
}

fn report(p: &Phase) {
    let (a, b) = (&p.raster_before, &p.raster_after);
    let jobs = b.gpu_jobs - a.gpu_jobs;
    let gpu_ms = b.gpu_ms_total - a.gpu_ms_total;
    let avg = p.cpu_us.iter().sum::<f64>() / p.cpu_us.len().max(1) as f64;
    println!(
        "{:<12} {:>4} fr {:>5.2}s | prepare+render us avg {:>5.1} p50 {:>5.1} p99 {:>6.1} max {:>7.1} | submit p99 {:>6.1} max {:>7.1} | miss-tile fr {:>4} (max {:>2}) no-preview fr {:>3} | tiles {:>4} prev {:>3} jobs {:>5} avg {:.2} ms | VRAM {:>4} MB pages {:>4} MB",
        p.name,
        p.cpu_us.len(),
        p.wall.as_secs_f64(),
        avg,
        pct(&p.cpu_us, 0.5),
        pct(&p.cpu_us, 0.99),
        pct(&p.cpu_us, 1.0),
        pct(&p.submit_us, 0.99),
        pct(&p.submit_us, 1.0),
        p.missing_frames,
        p.max_missing,
        p.blank_frames,
        b.tiles - a.tiles,
        b.previews - a.previews,
        jobs,
        if jobs > 0 { gpu_ms / jobs as f64 } else { 0.0 },
        p.peak_vram >> 20,
        p.peak_pages >> 20,
    );
}

fn main() {
    env_logger::init();
    let mut cfg = SyntheticConfig { page_count: 500, items_per_page: 20_000, ..Default::default() };
    let mut heavy = vec![(250usize, 1_000_000usize)];
    let (mut w, mut h, mut hz, mut zoom, mut tile) = (2560u32, 1440u32, 144.0f64, 1.5f64, 1024u32);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut v = || args.next().expect("missing value");
        match a.as_str() {
            "--pages" => cfg.page_count = v().parse().unwrap(),
            "--items" => cfg.items_per_page = v().parse().unwrap(),
            "--heavy" => {
                let s = v();
                let (p, n) = s.split_once(':').unwrap();
                heavy = vec![(p.parse().unwrap(), n.parse().unwrap())];
            }
            "--no-heavy" => heavy.clear(),
            "--size" => {
                let s = v();
                let (a, b) = s.split_once('x').unwrap();
                w = a.parse().unwrap();
                h = b.parse().unwrap();
            }
            "--hz" => hz = v().parse().unwrap(),
            "--zoom" => zoom = v().parse().unwrap(),
            "--tile" => tile = v().parse().unwrap(),
            "--delay" => cfg.load_delay = Duration::from_millis(v().parse().unwrap()),
            other => panic!("unknown argument {other}"),
        }
    }
    cfg.heavy_pages = heavy.clone();
    let heavy_page = heavy.first().map(|h| h.0).unwrap_or(cfg.page_count / 2).min(cfg.page_count - 1);

    let gpu = Gpu::headless().expect("no GPU");
    let info = gpu.adapter.get_info();
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let config = EngineConfig { tile_size: tile, ..Default::default() };
    println!(
        "{} ({:?}); {} pages x {} items, heavy {:?}; viewport {w}x{h} @ {hz} Hz, zoom {zoom}, tile {tile}, budget {} MB",
        info.name,
        info.backend,
        cfg.page_count,
        cfg.items_per_page,
        heavy,
        config.vram_budget >> 20
    );
    let engine = Engine::new(&gpu, format, config, Arc::new(|| {}));
    let source = SyntheticSource::new(cfg);
    let layout = Arc::new(source.layout());
    let target = OffscreenTarget::new(&gpu, w, h, format);
    let mut b = Bench {
        gpu,
        engine,
        target,
        frame_dt: Duration::from_secs_f64(1.0 / hz),
        inflight: Default::default(),
        next_deadline: Instant::now(),
        all_cpu: Vec::new(),
        slow_logged: 0,
    };
    b.engine.set_document(Some((source.clone() as Arc<dyn PageSource>, layout.clone())));

    let doc_w = layout.extent().width;
    let center_x = |z: f64| doc_w * 0.5 - w as f64 / z * 0.5;
    let start_page = heavy_page.saturating_sub(12);
    let mut view = ViewState {
        scroll: Point::new(center_x(zoom), layout.page_rect(start_page).y0),
        zoom,
        viewport_px: (w, h),
        viewport_origin_px: (0, 0),
        zooming: false,
        zoom_target: zoom,
        scroll_target: Point::new(center_x(zoom), layout.page_rect(start_page).y0),
        velocity: Vec2::ZERO,
    };
    let dt = 1.0 / hz;
    let mut phases = Vec::new();

    // Open: time to first full preview coverage and to complete.
    let mut p = b.phase("open");
    let t0 = Instant::now();
    let mut first_preview = None;
    loop {
        let s = b.frame(&view, &mut p);
        if first_preview.is_none() && s.missing_previews == 0 {
            first_preview = Some(t0.elapsed());
        }
        if s.missing_tiles == 0 && s.pending_jobs == 0 && s.missing_previews == 0 {
            break;
        }
        if t0.elapsed() > Duration::from_secs(60) {
            println!("open: timed out {s:?}");
            break;
        }
    }
    p.wall = t0.elapsed();
    p.raster_after = b.engine.raster_stats();
    println!(
        "open: previews of all visible pages after {:.1} ms, everything exact after {:.1} ms",
        first_preview.unwrap_or_default().as_secs_f64() * 1e3,
        p.wall.as_secs_f64() * 1e3
    );
    phases.push(p);

    // Scroll phases: (name, frames, velocity in points per second).
    for (name, frames, v) in [
        ("scroll-fast", 480, 9000.0),
        ("fling-up", 240, -16000.0),
        ("scroll-slow", 240, 1500.0),
    ] {
        let mut p = b.phase(name);
        let t = Instant::now();
        for _ in 0..frames {
            view.scroll.y = (view.scroll.y + v * dt).clamp(0.0, layout.extent().height);
            (view.zoom_target, view.scroll_target) = (view.zoom, view.scroll);
            view.velocity = Vec2::new(0.0, v);
            b.frame(&view, &mut p);
        }
        p.wall = t.elapsed();
        p.raster_after = b.engine.raster_stats();
        phases.push(p);
    }

    // Zoom sweep around the heavy page: 1.5 -> 6 -> 0.75 -> 1.5 (zooming),
    // then rest at 3.0 while exact tiles arrive.
    view.velocity = Vec2::ZERO;
    let hp = layout.page_rect(heavy_page);
    let anchor = Point::new(hp.center().x, hp.y0 + hp.height() * 0.3);
    let mut p = b.phase("zoom-sweep");
    let t = Instant::now();
    let n = 360;
    for i in 0..=n {
        let f = i as f64 / n as f64;
        // Octaves relative to `zoom`: up to +2 in the first half, down to -1.
        let e = (f * std::f64::consts::TAU).sin() * if f < 0.5 { 2.0 } else { 1.0 };
        let z = zoom * 2f64.powf(e);
        view.zoom = z;
        view.zooming = i < n;
        view.scroll = Point::new(anchor.x - w as f64 / z * 0.5, anchor.y - h as f64 / z * 0.5);
        (view.zoom_target, view.scroll_target) = (view.zoom, view.scroll);
        b.frame(&view, &mut p);
    }
    p.wall = t.elapsed();
    p.raster_after = b.engine.raster_stats();
    phases.push(p);

    let mut p = b.phase("zoom-settle");
    let t = Instant::now();
    view.zoom = 3.0;
    view.zooming = false;
    view.scroll = Point::new(anchor.x - w as f64 / 3.0 * 0.5, anchor.y - h as f64 / 3.0 * 0.5);
    (view.zoom_target, view.scroll_target) = (view.zoom, view.scroll);
    let mut settled = None;
    for _ in 0..288 {
        let s = b.frame(&view, &mut p);
        if settled.is_none() && s.missing_tiles == 0 {
            settled = Some(t.elapsed());
        }
    }
    p.wall = t.elapsed();
    p.raster_after = b.engine.raster_stats();
    println!(
        "zoom-settle: exact tiles at 3.0 over the 1M-item page after {:.1} ms",
        settled.map(|d| d.as_secs_f64() * 1e3).unwrap_or(f64::NAN)
    );
    phases.push(p);

    // Jump far away at the original zoom.
    let mut p = b.phase("jump");
    let t = Instant::now();
    view.zoom = zoom;
    let far = (heavy_page + 200) % layout.page_count();
    view.scroll = Point::new(center_x(zoom), layout.page_rect(far).y0);
    (view.zoom_target, view.scroll_target) = (view.zoom, view.scroll);
    let mut exact = None;
    for _ in 0..144 {
        let s = b.frame(&view, &mut p);
        if exact.is_none() && s.missing_tiles == 0 {
            exact = Some(t.elapsed());
        }
    }
    p.wall = t.elapsed();
    p.raster_after = b.engine.raster_stats();
    println!(
        "jump: exact tiles after {:.1} ms",
        exact.map(|d| d.as_secs_f64() * 1e3).unwrap_or(f64::NAN)
    );
    phases.push(p);

    println!();
    for p in &phases {
        report(p);
    }
    let rs = b.engine.raster_stats();
    let scroll_zoom: Vec<f64> = phases[1..].iter().flat_map(|p| p.cpu_us.iter().copied()).collect();
    println!(
        "\nALL {} frames (excluding open): prepare+render avg {:.1} us, p99 {:.1} us, max {:.1} us",
        scroll_zoom.len(),
        scroll_zoom.iter().sum::<f64>() / scroll_zoom.len() as f64,
        pct(&scroll_zoom, 0.99),
        pct(&scroll_zoom, 1.0)
    );
    let subs: Vec<f64> = phases[1..].iter().flat_map(|p| p.submit_us.iter().copied()).collect();
    println!(
        "UI-thread queue.submit of the frame: avg {:.1} us, p99 {:.1} us, max {:.1} us",
        subs.iter().sum::<f64>() / subs.len() as f64,
        pct(&subs, 0.99),
        pct(&subs, 1.0)
    );
    println!(
        "raster: {} tiles, {} previews, {} GPU jobs, job avg {:.2} ms, job max {:.2} ms (p99 {:.2}), tile max {:.2} ms, raster-thread submit CPU max {:.2} ms; {} page loads, {} encodes ({:.2} ms avg), {} dropped; peak VRAM {} MB",
        rs.tiles,
        rs.previews,
        rs.gpu_jobs,
        rs.gpu_ms_total / rs.gpu_jobs.max(1) as f64,
        rs.gpu_ms_max,
        rs.gpu_ms_p99,
        rs.tile_ms_max,
        rs.submit_ms_max,
        rs.page_loads,
        rs.encodes,
        rs.encode_ms_total / rs.encodes.max(1) as f64,
        rs.dropped,
        rs.peak_vram_bytes >> 20
    );
    let t = Instant::now();
    drop(b);
    println!("shutdown {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
}
