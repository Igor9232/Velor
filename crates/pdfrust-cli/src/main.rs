//! pdfrust-cli: headless verification tool for the PDF → display list → Vello path.
//!
//! ```text
//! pdfrust-cli render    <pdf> [--page N] [--scale S] [--tiles T] -o out.png
//! pdfrust-cli reference <pdf> [--page N] [--scale S] -o out.png
//! pdfrust-cli diff      <pdf> [--page N] [--scale S] [--tiles T] [-o diff.png] [--threshold PCT]
//! pdfrust-cli bench     <pdf> [--page N] [--scale S] [--tiles T]
//! pdfrust-cli gen-testdata [--out testdata]
//! ```
//! Pages are 1-based.

mod compare;
mod content;
mod exports;
mod edit;
mod gen;
mod gen_links;
mod gpu;
mod ocr;
mod pagetools;
mod redact;
mod secure;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use pdfrust_core::PageSource;
use pdfrust_core::kurbo::{Affine, Rect};
use pdfrust_core::vello::Scene;
use pdfrust_scene::{Document, PageList};

use gpu::Gpu;

mod docinfo;
mod icon;
mod prepress;

struct Args {
    cmd: String,
    input: Option<PathBuf>,
    page: usize,
    scale: f32,
    tiles: Option<u32>,
    out: Option<PathBuf>,
    threshold: f64,
    hinting: bool,
    only: Option<String>,
    pages: Option<usize>,
    find: Option<String>,
}

fn parse_args() -> Result<Args> {
    let mut it = std::env::args().skip(1);
    let cmd = it.next().ok_or_else(|| anyhow!(USAGE))?;
    let mut a = Args {
        cmd,
        input: None,
        page: 1,
        scale: 1.0,
        tiles: None,
        out: None,
        threshold: 2.0,
        hinting: false,
        only: None,
        pages: None,
        find: None,
    };
    while let Some(arg) = it.next() {
        let mut val = || it.next().ok_or_else(|| anyhow!("missing value for {arg}"));
        match arg.as_str() {
            "--page" | "-p" => a.page = val()?.parse()?,
            "--scale" | "-s" => a.scale = val()?.parse()?,
            "--tiles" | "-t" => a.tiles = Some(val()?.parse()?),
            "-o" | "--out" => a.out = Some(val()?.into()),
            "--threshold" => a.threshold = val()?.parse()?,
            "--hinting" => a.hinting = true,
            "--only" => a.only = Some(val()?),
            "--pages" => a.pages = Some(val()?.parse()?),
            "--find" => a.find = Some(val()?),
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            s if s.starts_with('-') => bail!("unknown flag {s}\n{USAGE}"),
            s => a.input = Some(s.into()),
        }
    }
    if a.page == 0 {
        bail!("pages are 1-based");
    }
    Ok(a)
}

const USAGE: &str = "usage:
  pdfrust-cli render    <pdf> [--page N] [--scale S] [--tiles T] -o out.png
  pdfrust-cli reference <pdf> [--page N] [--scale S] [--hinting] -o out.png
  pdfrust-cli diff      <pdf> [--page N] [--scale S] [--tiles T] [-o diff.png] [--threshold PCT] [--hinting]
  pdfrust-cli bench     <pdf> [--page N] [--scale S] [--tiles T]
  pdfrust-cli fingerprint <pdf> [--page N] [--scale S] [--tiles T]
  pdfrust-cli load-pages <pdf> [--page N] [--pages COUNT]
  pdfrust-cli text      <pdf> [--page N] [--pages COUNT] [--find TEXT]
  pdfrust-cli rotate-check <pdf> [--page N] [--scale S] [-o PREFIX]
  pdfrust-cli gen-testdata [--out DIR] [--only NAME]
  pdfrust-cli gen-icon  [--out DIR]   (default crates/pdfrust-app/assets)
page tools (pdfrust-cli <tool> --help):
  extract, split, merge, delete, insert, rotate
more page tools (pdfrust-cli <tool> --help): export-pages, watermark, page-numbers, bates, unstamp,
  nup, resize, crop, images-to-pdf, extract-images, outline, interleave
export formats (pdfrust-cli <tool> --help): pages-to-images (PNG/JPEG/TIFF), export-svg, export-markdown,
  export-html, export-docx, export-csv, encode-jpeg
  pdfrust-cli separations <pdf> [--page N] [--scale S] [-o PREFIX]
  pdfrust-cli print-info <pdf>
  pdfrust-cli info <pdf>
  pdfrust-cli attachments <pdf> [-o DIR]
  pdfrust-cli gen-print-test -o out.pdf
  pdfrust-cli ocr <pdf> [--lang hr] [--pages 1-5] [--dpi 300] [--out out.pdf | --text out.txt | --hocr out.hocr]
  pdfrust-cli ocr --languages   (ocr --help for all options)
  pdfrust-cli compare <old.pdf> <new.pdf> [--ignore-case] [--ignore-whitespace] [--report out.md] [--exit-code]
pages are 1-based; the reference renderer runs without hinting and glyph caching
unless --hinting is given (the GPU path draws exact, unhinted outlines).";

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let code = match run() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            2
        }
    };
    std::process::exit(code);
}

fn run() -> Result<i32> {
    if let Some(r) = edit::dispatch() {
        return r;
    }
    if let Some(r) = secure::dispatch() {
        return r;
    }
    if let Some(r) = pagetools::dispatch() {
        return r;
    }
    if let Some(r) = redact::dispatch() {
        return r;
    }
    if let Some(r) = exports::dispatch() {
        return r;
    }
    if let Some(r) = content::dispatch() {
        return r;
    }
    if let Some(r) = ocr::dispatch() {
        return r;
    }
    if let Some(r) = compare::dispatch() {
        return r;
    }
    let a = parse_args()?;
    match a.cmd.as_str() {
        "gen-testdata" => {
            let dir = a.out.clone().or(a.input.clone()).unwrap_or_else(|| "testdata".into());
            match &a.only {
                Some(name) => gen::generate_only(&dir, name)?,
                None => gen::generate(&dir)?,
            }
            Ok(0)
        }
        "render" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            let out = a.out.clone().ok_or_else(|| anyhow!("-o is required"))?;
            let doc = Document::open(input)?;
            let mut gpu = Gpu::new()?;
            let r = gpu_render(&doc, a.page - 1, a.scale, a.tiles, &mut gpu)?;
            write_png(&out, r.width, r.height, &r.pixels)?;
            println!("{}x{} -> {}", r.width, r.height, out.display());
            Ok(0)
        }
        "reference" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            let out = a.out.clone().ok_or_else(|| anyhow!("-o is required"))?;
            let (w, h, px) = reference_render(input, a.page - 1, a.scale, a.hinting)?;
            write_png(&out, w, h, &px)?;
            println!("{w}x{h} -> {}", out.display());
            Ok(0)
        }
        "diff" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            let doc = Document::open(input)?;
            let mut gpu = Gpu::new()?;
            let g = gpu_render(&doc, a.page - 1, a.scale, a.tiles, &mut gpu)?;
            let (w, h, refpx) = reference_render(input, a.page - 1, a.scale, a.hinting)?;
            if (w, h) != (g.width, g.height) {
                bail!("size mismatch: gpu {}x{} vs reference {w}x{h}", g.width, g.height);
            }
            let d = diff(&g.pixels, &refpx, w, h);
            let renders: usize = g.tiles.iter().map(|t| t.renders).sum();
            if renders > g.tiles.len() {
                println!("note: {} Vello renders for {} tiles (regions split to fit Vello's GPU buffers)", renders, g.tiles.len());
            }
            println!(
                "{}: page {} scale {} {}: {:.3}% pixels differ (>16), mean abs diff {:.3}",
                input.display(),
                a.page,
                a.scale,
                a.tiles.map_or("whole".to_string(), |t| format!("tiles {t}")),
                d.percent,
                d.mean
            );
            if let Some(out) = &a.out {
                write_png(out, w, h, &d.image)?;
                let stem = out.with_extension("");
                write_png(&PathBuf::from(format!("{}.gpu.png", stem.display())), w, h, &g.pixels)?;
                write_png(&PathBuf::from(format!("{}.ref.png", stem.display())), w, h, &refpx)?;
            }
            Ok(if d.percent > a.threshold { 1 } else { 0 })
        }
        "bench" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            bench(input, a.page - 1, a.scale, a.tiles.unwrap_or(1024))?;
            Ok(0)
        }
        "fingerprint" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            fingerprint(input, a.page - 1, a.scale, a.tiles.unwrap_or(512))?;
            Ok(0)
        }
        "load-pages" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            load_pages(input, a.page - 1, a.pages)?;
            Ok(0)
        }
        "info" => {
            docinfo::info(a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?)?;
            Ok(0)
        }
        "attachments" => {
            docinfo::attachments(a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?, a.out.as_deref())?;
            Ok(0)
        }
        "gen-icon" => {
            let dir = a.out.clone().unwrap_or_else(|| PathBuf::from("crates/pdfrust-app/assets"));
            icon::generate(&dir)?;
            Ok(0)
        }
        "rotate-check" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            rotate_check(input, a.page - 1, a.scale, a.out.as_deref())
        }
        "text" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            text(input, a.page - 1, a.pages, a.find.as_deref())?;
            Ok(0)
        }
        "separations" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            prepress::separations(input, a.page - 1, a.scale, a.out.as_deref())?;
            Ok(0)
        }
        "print-info" => {
            let input = a.input.as_ref().ok_or_else(|| anyhow!(USAGE))?;
            prepress::print_info(input)?;
            Ok(0)
        }
        "gen-print-test" => {
            let out = a.out.clone().or(a.input.clone()).ok_or_else(|| anyhow!("-o is required"))?;
            prepress::gen_print_test(&out)?;
            Ok(0)
        }
        _ => bail!("unknown command {}\n{USAGE}", a.cmd),
    }
}

/// Pixel size of a page at `scale`, truncated like hayro does.
fn page_pixels(doc: &Document, page: usize, scale: f32) -> (u32, u32) {
    let s = doc.page_size(page);
    ((s.width as f32 * scale) as u32, (s.height as f32 * scale) as u32)
}

struct GpuRender {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    tiles: Vec<TileStat>,
}

#[derive(Clone, Copy, Default)]
struct TileStat {
    encode: Duration,
    /// Time spent estimating costs to decide splits.
    cost: Duration,
    gpu: Duration,
    items: usize,
    image_pixels: u64,
    max_image_pixels: u64,
    tile_pixels: u64,
    /// Number of Vello renders this tile needed (> 1 when split to fit
    /// Vello's fixed GPU buffers).
    renders: usize,
}

/// Disable automatic splitting of over-budget regions (`PDFRUST_NO_SPLIT=1`).
fn split_enabled() -> bool {
    std::env::var_os("PDFRUST_NO_SPLIT").is_none()
}

fn gpu_render(doc: &Document, page: usize, scale: f32, tiles: Option<u32>, gpu: &mut Gpu) -> Result<GpuRender> {
    if page >= doc.page_count() {
        bail!("page {} out of range (document has {})", page + 1, doc.page_count());
    }
    let list = doc.load_page_list(page)?;
    let (w, h) = page_pixels(doc, page, scale);
    let tile = tiles.unwrap_or(w.max(h).max(1));
    let mut out = Canvas { width: w, pixels: vec![255u8; (w * h * 4) as usize] };
    let mut stats = Vec::new();
    let nx = w.div_ceil(tile);
    let ny = h.div_ceil(tile);
    for ty in 0..ny {
        for tx in 0..nx {
            let (x0, y0) = (tx * tile, ty * tile);
            let tw = tile.min(w - x0);
            let th = tile.min(h - y0);
            let mut st = TileStat { tile_pixels: tw as u64 * th as u64, ..Default::default() };
            render_rect(&list, gpu, scale as f64, (x0, y0, tw, th), &mut out, &mut st)?;
            stats.push(st);
        }
    }
    Ok(GpuRender { width: w, height: h, pixels: out.pixels, tiles: stats })
}

struct Canvas {
    width: u32,
    pixels: Vec<u8>,
}

/// Encode and render one pixel rectangle of the page. If the region would
/// overflow Vello's fixed GPU buffers it is split in halves recursively.
fn render_rect(
    list: &PageList,
    gpu: &mut Gpu,
    s: f64,
    (x0, y0, tw, th): (u32, u32, u32, u32),
    out: &mut Canvas,
    st: &mut TileStat,
) -> Result<()> {
    let region = Rect::new(x0 as f64 / s, y0 as f64 / s, (x0 + tw) as f64 / s, (y0 + th) as f64 / s);
    let transform = Affine::translate((-(x0 as f64), -(y0 as f64))) * Affine::scale(s);
    // Vello 0.12 also cannot render targets with more than 256 bins of
    // 256x256 px (vello#680), e.g. a whole poster page in one piece.
    let too_big = tw.div_ceil(256) * th.div_ceil(256) > 256;
    let mut fits = || {
        let t0 = Instant::now();
        let fits = list.region_cost(region, transform).fits_vello();
        st.cost += t0.elapsed();
        fits
    };
    if split_enabled() && (too_big || ((tw > 32 || th > 32) && !fits())) {
        if tw >= th {
            let a = tw / 2;
            render_rect(list, gpu, s, (x0, y0, a, th), out, st)?;
            render_rect(list, gpu, s, (x0 + a, y0, tw - a, th), out, st)?;
        } else {
            let a = th / 2;
            render_rect(list, gpu, s, (x0, y0, tw, a), out, st)?;
            render_rect(list, gpu, s, (x0, y0 + a, tw, th - a), out, st)?;
        }
        return Ok(());
    }
    let mut scene = Scene::new();
    let t0 = Instant::now();
    let es = list.encode_region_stats(&mut scene, region, transform);
    st.encode += t0.elapsed();
    let (px, gpu_time) = gpu.render(&scene, tw, th)?;
    st.gpu += gpu_time;
    st.items += es.items;
    st.image_pixels += es.image_pixels;
    st.max_image_pixels = st.max_image_pixels.max(es.max_image_pixels);
    st.renders += 1;
    let w = out.width as usize;
    for row in 0..th as usize {
        let dst = ((y0 as usize + row) * w + x0 as usize) * 4;
        out.pixels[dst..dst + tw as usize * 4].copy_from_slice(&px[row * tw as usize * 4..(row + 1) * tw as usize * 4]);
    }
    Ok(())
}

fn reference_render(path: &Path, page: usize, scale: f32, hinting: bool) -> Result<(u32, u32, Vec<u8>)> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::hayro_syntax::Pdf;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};

    let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let pdf = Pdf::new(Arc::new(data)).map_err(|e| anyhow!("hayro: {e:?}"))?;
    let pages = pdf.pages();
    let p = pages.get(page).ok_or_else(|| anyhow!("page {} out of range", page + 1))?;
    let cache = RenderCache::new();
    let pix = hayro::render(
        p,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings { hinting, glyph_caching: hinting, ..Default::default() },
        &PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE },
    );
    let (w, h) = (pix.width() as u32, pix.height() as u32);
    Ok((w, h, pix.data_as_u8_slice().to_vec()))
}

struct Diff {
    percent: f64,
    mean: f64,
    image: Vec<u8>,
}

fn diff(a: &[u8], b: &[u8], w: u32, h: u32) -> Diff {
    let n = (w as usize) * (h as usize);
    let mut bad = 0usize;
    let mut sum = 0u64;
    let mut image = vec![0u8; n * 4];
    for i in 0..n {
        let pa = &a[i * 4..i * 4 + 4];
        let pb = &b[i * 4..i * 4 + 4];
        let mut m = 0u8;
        for c in 0..3 {
            let d = pa[c].abs_diff(pb[c]);
            sum += d as u64;
            m = m.max(d);
        }
        if m > 16 {
            bad += 1;
        }
        // Faded reference with differences in red.
        let gray = ((pb[0] as u32 + pb[1] as u32 + pb[2] as u32) / 3) as u8;
        let faded = 192 + gray / 4;
        let o = &mut image[i * 4..i * 4 + 4];
        if m > 16 {
            o.copy_from_slice(&[255, 255 - m.saturating_mul(2), 0, 255]);
        } else {
            o.copy_from_slice(&[faded, faded, faded, 255]);
        }
    }
    Diff {
        percent: if n == 0 { 0.0 } else { bad as f64 * 100.0 / n as f64 },
        mean: if n == 0 { 0.0 } else { sum as f64 / (n as f64 * 3.0) },
        image,
    }
}

fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header()?;
    writer.write_image_data(rgba)?;
    Ok(())
}

fn fmt_ms(d: Duration) -> String {
    format!("{:.3} ms", d.as_secs_f64() * 1000.0)
}

fn summary(v: &[Duration]) -> String {
    if v.is_empty() {
        return "-".into();
    }
    let min = v.iter().min().unwrap();
    let max = v.iter().max().unwrap();
    let avg = v.iter().sum::<Duration>() / v.len() as u32;
    format!("min {} / avg {} / max {}", fmt_ms(*min), fmt_ms(avg), fmt_ms(*max))
}

/// 64-bit FNV-1a over everything in a scene encoding that determines what
/// is drawn (streams, styles, transforms, gradient stops, image pixels), but
/// not identities such as image blob ids. Equal fingerprints mean the GPU
/// is given the same work.
fn scene_hash(scene: &Scene) -> u64 {
    use pdfrust_core::vello::low_level::vello_encoding::Patch;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let e = scene.encoding();
    let words = |v: &[u32]| v.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    eat(&e.path_tags.iter().map(|t| t.0).collect::<Vec<u8>>());
    eat(&words(&e.path_data));
    eat(&words(&e.draw_tags.iter().map(|t| t.0).collect::<Vec<u32>>()));
    eat(&words(&e.draw_data));
    for t in &e.transforms {
        for v in t.matrix.iter().chain(&t.translation) {
            eat(&v.to_bits().to_le_bytes());
        }
    }
    for s in &e.styles {
        eat(&s.flags_and_miter_limit.to_le_bytes());
        eat(&s.line_width.to_bits().to_le_bytes());
    }
    eat(format!("{:?}", e.resources.color_stops).as_bytes());
    for p in &e.resources.patches {
        match p {
            Patch::Image { draw_data_offset, image } => {
                eat(&draw_data_offset.to_le_bytes());
                eat(&image.width.to_le_bytes());
                eat(&image.height.to_le_bytes());
                eat(format!("{:?} {:?}", image.format, image.alpha_type).as_bytes());
                eat(image.data.data());
            }
            Patch::Ramp { draw_data_offset, stops, .. } => {
                eat(&draw_data_offset.to_le_bytes());
                eat(&stops.start.to_le_bytes());
                eat(&stops.end.to_le_bytes());
            }
            Patch::GlyphRun { index } => eat(&index.to_le_bytes()),
        }
    }
    eat(&e.n_paths.to_le_bytes());
    eat(&e.n_path_segments.to_le_bytes());
    eat(&e.n_clips.to_le_bytes());
    h
}

/// Print scene fingerprints of the whole page and of every `tile` px tile
/// at `scale` (or at 1, 0.3 and 0.1 when `scale` is 1), to compare builds.
fn fingerprint(path: &Path, page: usize, scale: f32, tile: u32) -> Result<()> {
    let doc = Document::open(path)?;
    let list = doc.load_page_list(page)?;
    let size = doc.page_size(page);
    let scales: Vec<f32> = if scale == 1.0 { vec![1.0, 0.3, 0.1] } else { vec![scale] };
    for s in scales {
        let (w, h) = page_pixels(&doc, page, s);
        let t = Affine::scale(s as f64);
        let mut scene = Scene::new();
        let st = list.encode_region_stats(&mut scene, Rect::new(0.0, 0.0, size.width, size.height), t);
        println!("scale {s} whole: {:016x} ({} items)", scene_hash(&scene), st.items);
        let mut all: u64 = 0;
        for ty in 0..h.div_ceil(tile) {
            for tx in 0..w.div_ceil(tile) {
                let (x0, y0) = (tx * tile, ty * tile);
                let (tw, th) = (tile.min(w - x0), tile.min(h - y0));
                let sf = s as f64;
                let region = Rect::new(x0 as f64 / sf, y0 as f64 / sf, (x0 + tw) as f64 / sf, (y0 + th) as f64 / sf);
                let transform = Affine::translate((-(x0 as f64), -(y0 as f64))) * t;
                let mut scene = Scene::new();
                list.encode_region_stats(&mut scene, region, transform);
                let hh = scene_hash(&scene);
                all = all.rotate_left(5) ^ hh;
                println!("scale {s} tile {tx},{ty}: {hh:016x}");
            }
        }
        println!("scale {s} tiles: {all:016x}");
    }
    Ok(())
}

/// Render a page through `RotatedSource` turned by each quarter and compare
/// with the unturned rendering turned as an image. Exit code 1 if a turn
/// differs on more than 0.5 % of the pixels (by more than 16 in a channel).
fn rotate_check(path: &Path, page: usize, scale: f32, out: Option<&Path>) -> Result<i32> {
    use pdfrust_core::kurbo::Size;
    use pdfrust_core::{RotatedSource, Rotation};

    let doc = Document::open(path)?;
    if page >= doc.page_count() {
        bail!("page out of range");
    }
    let inner = doc.page_size(page);
    let s = scale as f64;
    let (w, h) = ((inner.width * s) as u32, (inner.height * s) as u32);
    let mut gpu = Gpu::new()?;
    let base: Arc<dyn PageSource> = doc.clone();
    let mut render = |rot: Rotation| -> Result<(u32, u32, Vec<u8>)> {
        let src = RotatedSource::new(base.clone(), rot);
        let content = src.load_page(page)?;
        let (rw, rh) = if rot.swaps() { (h, w) } else { (w, h) };
        let turned = rot.size(inner);
        let region = Rect::new(0.0, 0.0, turned.width, turned.height);
        // Device transform under which pixel (x, y) of the unturned image
        // lands exactly on pixel (x', y') of the image turned by `rot`.
        let pixel_turn = rot.transform(Size::new(w as f64, h as f64));
        let t = pixel_turn * Affine::scale(s) * rot.transform(inner).inverse();
        if !content.preflight(region, t).fits {
            bail!("page {} does not fit one render at scale {scale}; use a smaller --scale", page + 1);
        }
        let mut scene = Scene::new();
        content.encode_region(&mut scene, region, t);
        let (px, _) = gpu.render(&scene, rw, rh)?;
        Ok((rw, rh, px))
    };
    let (bw, bh, base_px) = render(Rotation::None)?;
    let mut worst = 0.0f64;
    for rot in [Rotation::Cw90, Rotation::Cw180, Rotation::Cw270] {
        let (rw, rh, px) = render(rot)?;
        // The unturned image turned as pixels.
        let mut expect = vec![0u8; px.len()];
        for y in 0..bh {
            for x in 0..bw {
                let (tx, ty) = match rot {
                    Rotation::Cw90 => (bh - 1 - y, x),
                    Rotation::Cw180 => (bw - 1 - x, bh - 1 - y),
                    Rotation::Cw270 => (y, bw - 1 - x),
                    Rotation::None => (x, y),
                };
                let src = ((y * bw + x) * 4) as usize;
                let dst = ((ty * rw + tx) * 4) as usize;
                expect[dst..dst + 4].copy_from_slice(&base_px[src..src + 4]);
            }
        }
        let (mut differ, mut sum, mut max) = (0u64, 0u64, 0u8);
        for (a, b) in px.as_chunks::<4>().0.iter().zip(expect.as_chunks::<4>().0) {
            let d = (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0);
            differ += (d > 16) as u64;
            sum += d as u64;
            max = max.max(d);
        }
        if let Some(out) = out {
            // `-o PREFIX`: both images of each turn, to look at.
            let name = |what: &str| PathBuf::from(format!("{}-{}{what}.png", out.display(), rot.degrees()));
            write_png(&name(""), rw, rh, &px)?;
            write_png(&name("-expected"), rw, rh, &expect)?;
        }
        let n = (rw * rh).max(1) as f64;
        let pct = differ as f64 * 100.0 / n;
        worst = worst.max(pct);
        println!(
            "{}: page {} {}x{} turned {:>3}: {:.3}% pixels differ (>16), mean {:.3}, max {}",
            path.display(),
            page + 1,
            rw,
            rh,
            rot.degrees(),
            pct,
            sum as f64 / n,
            max
        );
    }
    Ok(if worst > 0.5 { 1 } else { 0 })
}

/// Print the text of `count` pages (one by default) as the search sees it,
/// or with `find` the occurrences of that text and where they are, and the
/// time the extraction took.
fn text(path: &Path, first: usize, count: Option<usize>, find: Option<&str>) -> Result<()> {
    let doc = Document::open(path)?;
    let end = (first + count.unwrap_or(1)).min(doc.page_count());
    if first >= end {
        bail!("page out of range");
    }
    let needle = match find {
        Some(f) => Some(pdfrust_scene::Needle::new(f).ok_or_else(|| anyhow!("nothing to look for"))?),
        None => None,
    };
    let t0 = Instant::now();
    let (mut chars, mut hits) = (0usize, 0usize);
    for page in first..end {
        let text = doc.page_text(page)?;
        chars += text.len();
        match &needle {
            None => println!("--- page {} ({} characters)
{}", page + 1, text.len(), text.text()),
            Some(n) => {
                for m in text.find(n) {
                    hits += 1;
                    let r = m.rects.first().copied().unwrap_or_default();
                    println!(
                        "page {} chars {}..{}  {} rect(s), first {:.1},{:.1} - {:.1},{:.1}",
                        page + 1,
                        m.range.start,
                        m.range.end,
                        m.rects.len(),
                        r.x0,
                        r.y0,
                        r.x1,
                        r.y1
                    );
                }
            }
        }
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let pages = end - first;
    match needle {
        Some(_) => eprintln!("{hits} occurrence(s) on {pages} page(s), {chars} characters, {ms:.1} ms ({:.2} ms per page)", ms / pages as f64),
        None => eprintln!("{pages} page(s), {chars} characters, {ms:.1} ms ({:.2} ms per page)", ms / pages as f64),
    }
    Ok(())
}

/// Load `count` pages (all from `first` on by default) one after the other,
/// complete (draft + deferred images), as a viewer scrolling through the
/// document would, and report the time per page and the document-wide
/// object cache.
fn load_pages(path: &Path, first: usize, count: Option<usize>) -> Result<()> {
    use pdfrust_core::PageContent;

    let doc = Document::open(path)?;
    let end = count.map_or(doc.page_count(), |c| (first + c).min(doc.page_count()));
    if first >= end {
        bail!("page out of range");
    }
    let mut times = Vec::with_capacity(end - first);
    let mut items = 0;
    // Kept, as a viewer keeps the pages around it.
    let mut loaded = Vec::with_capacity(end - first);
    for i in first..end {
        let t0 = Instant::now();
        let p = doc.load_page_list(i)?;
        times.push(t0.elapsed());
        items += p.item_count();
        loaded.push(p);
    }
    let total: Duration = times.iter().sum();
    let n = times.len() as u32;
    println!("file:        {}", path.display());
    println!(
        "load_page:   {} pages, {} per page on average (first {}, {}), {} items",
        n,
        fmt_ms(total / n),
        fmt_ms(times[0]),
        summary(&times),
        items
    );
    let (objects, programs) = doc.object_cache_entries();
    println!("object cache: {objects} colour spaces / ICC profiles, {programs} font programs");
    println!("images:      {} decoded through the document's image registry", doc.image_decodes());
    drop(loaded);
    Ok(())
}

fn bench(path: &Path, page: usize, scale: f32, tile: u32) -> Result<()> {
    use pdfrust_core::PageContent;

    let t0 = Instant::now();
    let doc = Document::open(path)?;
    let open = t0.elapsed();
    println!("file:        {}", path.display());
    println!("open:        {} ({} pages)", fmt_ms(open), doc.page_count());
    if page >= doc.page_count() {
        bail!("page out of range");
    }
    // What the viewer does: a quick draft first (large images deferred),
    // then the complete page.
    let t0 = Instant::now();
    let draft = doc.load_page_draft(page)?;
    let draft_time = t0.elapsed();
    let ds = draft.stats();
    // Each stage the viewer would show: the draft, a low-resolution preview
    // (when the page's large images allow one), the complete page.
    let mut stages = Vec::new();
    let mut list = draft.clone();
    while list.is_draft() {
        let next = list.refined().context("completing the draft failed")?;
        stages.push((t0.elapsed(), next.is_draft()));
        // Keep the previous stage alive until the next one exists, as the
        // engine keeps drawing it.
        list = next;
    }
    let load = t0.elapsed();
    drop(draft);
    let st = list.stats();
    let size = doc.page_size(page);
    println!("page:        {} ({:.0} x {:.0} pt)", page + 1, size.width, size.height);
    println!(
        "draft:       {} ({} large images deferred, {} px)",
        fmt_ms(draft_time),
        ds.deferred_images,
        ds.deferred_pixels
    );
    for (t, still_draft) in &stages {
        if *still_draft {
            println!("preview:     {} (low-resolution images)", fmt_ms(*t));
        }
    }
    println!("load_page:   {} (draft + deferred images)", fmt_ms(load));
    println!(
        "items:       {} (glyphs {}, images {}, {} image px)",
        list.item_count(),
        st.glyphs,
        st.images,
        st.image_pixels
    );

    // Whole page encode for comparison with per-tile cost.
    let (w, h) = page_pixels(&doc, page, scale);
    let mut times = Vec::new();
    for _ in 0..3 {
        let mut scene = Scene::new();
        let t0 = Instant::now();
        list.encode_region(&mut scene, Rect::new(0.0, 0.0, size.width, size.height), Affine::scale(scale as f64));
        times.push(t0.elapsed());
    }
    println!("whole-page encode ({}x{} px): {}", w, h, summary(&times));
    // Cost estimates over the whole page (what the engine plans splits with).
    let whole = Rect::new(0.0, 0.0, size.width, size.height);
    let t = Affine::scale(scale as f64);
    let mut pre = Vec::new();
    let mut grid = Vec::new();
    for _ in 0..3 {
        let t0 = Instant::now();
        std::hint::black_box(list.preflight(whole, t));
        pre.push(t0.elapsed());
        let t0 = Instant::now();
        std::hint::black_box(list.cost_grid(whole, t, 64, 64));
        grid.push(t0.elapsed());
    }
    println!("whole-page preflight: {}", summary(&pre));
    println!("whole-page cost_grid 64x64: {}", summary(&grid));
    println!(
        "byte_size:   {:.2} MB (after whole-page encode; {:.2} MB of it image pixels in temporary files)",
        list.byte_size() as f64 / 1e6,
        st.mapped_image_bytes as f64 / 1e6
    );

    let mut gpu = Gpu::new()?;
    println!("gpu:         {}", gpu.adapter_name);
    // Warm-up (shader compilation, allocations).
    let _ = gpu_render(&doc, page, scale.min(0.25), Some(tile), &mut gpu)?;
    let r = gpu_render(&doc, page, scale, Some(tile), &mut gpu)?;
    let enc: Vec<Duration> = r.tiles.iter().map(|t| t.encode).collect();
    let gt: Vec<Duration> = r.tiles.iter().map(|t| t.gpu).collect();
    let items: Vec<usize> = r.tiles.iter().map(|t| t.items).collect();
    let img_max = r.tiles.iter().map(|t| t.image_pixels).max().unwrap_or(0);
    let img_single = r.tiles.iter().map(|t| t.max_image_pixels).max().unwrap_or(0);
    let tile_px = r.tiles.iter().map(|t| t.tile_pixels).max().unwrap_or(0);
    let renders: usize = r.tiles.iter().map(|t| t.renders).sum();
    println!("tiles:       {} of {}x{} px at scale {} ({} Vello renders)", r.tiles.len(), tile, tile, scale, renders);
    println!("tile encode: {}", summary(&enc));
    let cost: Vec<Duration> = r.tiles.iter().map(|t| t.cost).collect();
    println!("tile cost:   {} (split estimates per tile)", summary(&cost));
    println!("tile gpu:    {}", summary(&gt));
    println!(
        "tile items:  min {} / avg {:.0} / max {}",
        items.iter().min().unwrap_or(&0),
        items.iter().sum::<usize>() as f64 / items.len().max(1) as f64,
        items.iter().max().unwrap_or(&0)
    );
    println!(
        "tile image px: max total {} / max single {} (tile = {} px, ratio {:.2})",
        img_max,
        img_single,
        tile_px,
        img_max as f64 / tile_px.max(1) as f64
    );
    println!("byte_size:   {:.2} MB (after tiled render)", list.byte_size() as f64 / 1e6);
    Ok(())
}
