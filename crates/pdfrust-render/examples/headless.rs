//! Drive the engine against an offscreen target with a synthetic document
//! until nothing is missing, then write a PNG.
//!
//! cargo run -p pdfrust-render --example headless -- [options]
//!   --pages N         page count (default 20)
//!   --items N         items per page (default 4000)
//!   --heavy P:N       page P gets N items (repeatable)
//!   --page P          scroll so that page P is at the top (default 0)
//!   --dy PT           extra vertical scroll in points (default 0)
//!   --dx PT           horizontal scroll in points (default 0)
//!   --zoom Z          pixels per point (default 1.5)
//!   --size WxH        viewport size (default 1600x1000)
//!   --tile N          tile size (default 1024)
//!   --delay MS        load_page delay (default 0)
//!   --first-frame     also write the very first frame (fallback state)
//!   --out PATH        output PNG (default out/headless.png)

use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfrust_core::{wgpu, DocLayout, EngineConfig, PageSource};
use pdfrust_render::offscreen::{view_at, OffscreenTarget};
use pdfrust_render::readback::save_png;
use pdfrust_render::synthetic::{SyntheticConfig, SyntheticSource};
use pdfrust_render::{Engine, Gpu};

fn main() {
    env_logger::init();
    let mut cfg = SyntheticConfig { page_count: 20, items_per_page: 4000, ..Default::default() };
    let (mut page, mut dx, mut dy, mut zoom) = (0usize, 0.0f64, 0.0f64, 1.5f64);
    let (mut w, mut h, mut tile) = (1600u32, 1000u32, 1024u32);
    let mut out = String::from("out/headless.png");
    let mut first_frame = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut v = || args.next().expect("missing value");
        match a.as_str() {
            "--pages" => cfg.page_count = v().parse().unwrap(),
            "--items" => cfg.items_per_page = v().parse().unwrap(),
            "--heavy" => {
                let s = v();
                let (p, n) = s.split_once(':').expect("--heavy P:N");
                cfg.heavy_pages.push((p.parse().unwrap(), n.parse().unwrap()));
            }
            "--page" => page = v().parse().unwrap(),
            "--dx" => dx = v().parse().unwrap(),
            "--dy" => dy = v().parse().unwrap(),
            "--zoom" => zoom = v().parse().unwrap(),
            "--size" => {
                let s = v();
                let (a, b) = s.split_once('x').expect("--size WxH");
                w = a.parse().unwrap();
                h = b.parse().unwrap();
            }
            "--tile" => tile = v().parse().unwrap(),
            "--delay" => cfg.load_delay = Duration::from_millis(v().parse().unwrap()),
            "--landscape-every" => cfg.landscape_every = v().parse().unwrap(),
            "--first-frame" => first_frame = true,
            "--out" => out = v(),
            other => panic!("unknown argument {other}"),
        }
    }

    let gpu = Gpu::headless().expect("no GPU");
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let config = EngineConfig { tile_size: tile, ..Default::default() };
    let mut engine = Engine::new(&gpu, format, config, Arc::new(|| {}));
    let source = SyntheticSource::new(cfg);
    let layout = Arc::new(source.layout());
    let doc_y = layout.page_rect(page.min(layout.page_count() - 1)).y0 - DocLayout::DEFAULT_GAP * 0.5;
    engine.set_document(Some((source.clone() as Arc<dyn PageSource>, layout)));

    let target = OffscreenTarget::new(&gpu, w, h, format);
    let view = view_at(&target, (dx, doc_y + dy), zoom);
    let t0 = Instant::now();
    if first_frame {
        let bg = engine.config().background;
        let stats = target.frame(&gpu, &mut engine, &view, bg).stats;
        let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
        let rgba = target.read_rgba(&gpu).unwrap();
        let p = out.replace(".png", "-first.png");
        save_png(&p, w, h, &rgba).unwrap();
        println!("first frame: {stats:?} -> {p}");
    }
    let (stats, done) = target.render_until_complete(&gpu, &mut engine, &view, Duration::from_secs(60));
    let elapsed = t0.elapsed();
    let rgba = target.read_rgba(&gpu).unwrap();
    save_png(&out, w, h, &rgba).unwrap();
    let rs = engine.raster_stats();
    println!(
        "{} in {:.0} ms: {stats:?}\n{rs:?}\nexact scale {:.6} -> {out}",
        if done { "complete" } else { "TIMED OUT" },
        elapsed.as_secs_f64() * 1e3,
        pdfrust_render::exact_scale(zoom)
    );
}
