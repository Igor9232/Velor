//! Rasterizing a placed page in bands with a Vello renderer of its own.
//!
//! Printing renders on a wgpu device of its own, made on the view's adapter
//! (`Rasterizer::new`): its queue and its waits never hold up the view's
//! (a wait on a shared device waits for the view's work too, and blocks
//! the view's submissions while it lasts). The renderer is made once
//! (shader compilation) and kept for later jobs and previews
//! ([`with_cached`]); render targets and the readback buffer are freed after
//! each job. Each band is rendered in full-width strips of about a
//! megapixel (a GPU job as short as an engine tile), and strips whose
//! content would overflow Vello's fixed GPU buffers are halved until they
//! fit (as `pdfrust-cli render` does). Strips are read back straight into
//! the band, which is already in the form the printer takes (a bottom-up
//! 24-bit DIB). Only one band of pixels exists at a time; a page of up to
//! ~42 Mpx (A4 or Letter at 600 dpi) is one band, so a "Print to PDF" file
//! holds one image per page (abutting images show hairline seams in PDF
//! viewers). Pure black and grayscale are applied to each band
//! (`color.rs`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pdfrust_core::kurbo::{Affine, Rect};
use pdfrust_core::peniko::Color;
use pdfrust_core::vello::{AaConfig, AaSupport, RenderParams, Renderer, RendererOptions, Scene};
use pdfrust_core::wgpu;
use pdfrust_render::Gpu;
use pdfrust_scene::PageList;

use super::color::{ColorFix, K100_FALLBACK};
use super::layout::Placement;
use super::PrintError;

/// A strip that takes longer than this on the GPU means a hung device.
const GPU_TIMEOUT: Duration = Duration::from_secs(60);

/// A page whose DIB fits this is sent as one band.
const ONE_BAND_BYTES: u64 = 128 << 20;
/// Otherwise bands of about this size.
const BAND_BYTES: u64 = 64 << 20;

/// How a page is cut for rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Banding {
    /// Raster rows per band (the band is what is sent to the printer).
    pub rows: u32,
    /// Rows rendered in one Vello render (the band's whole width).
    pub strip: u32,
}

impl Banding {
    /// One band up to ~128 MB, else ~64 MB bands; strips of ~1.3 Mpx.
    pub fn for_size(width: u32, height: u32) -> Self {
        let stride = dib_stride(width) as u64;
        let rows = if stride * height as u64 <= ONE_BAND_BYTES { height } else { (BAND_BYTES / stride).max(16) as u32 };
        Banding { rows: rows.max(1), strip: (1_300_000 / width.max(1)).clamp(16, 1024) }
    }
}

/// Bytes per row of a 24-bit DIB `width` pixels wide.
pub fn dib_stride(width: u32) -> usize {
    (width as usize * 3).div_ceil(4) * 4
}

/// One band of a page's raster, rows `y0..y0 + rows`, as a bottom-up 24-bit
/// BGR DIB (rows padded to 4 bytes), as `StretchDIBits` takes it.
pub struct Band<'a> {
    pub y0: u32,
    pub rows: u32,
    pub width: u32,
    pub dib: &'a [u8],
}

impl Band<'_> {
    /// RGB of pixel `x` of band row `y` (counted from the band's top).
    pub fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let i = (self.rows - 1 - y) as usize * dib_stride(self.width) + x as usize * 3;
        [self.dib[i + 2], self.dib[i + 1], self.dib[i]]
    }
}

/// Copy `h` rows of `w` RGBA pixels (`src`, rows `src_stride` bytes apart)
/// into a bottom-up BGR DIB `rows` rows high and `dib_w` pixels wide, at
/// pixel `x` of row `y` (counted from the top).
/// Uses AVX2 when the CPU has it (the build baseline is x86-64-v2), else
/// [`rgba_into_dib_scalar`]; both give the same bytes.
#[allow(clippy::too_many_arguments)]
pub fn rgba_into_dib(src: &[u8], src_stride: usize, w: usize, h: usize, dib: &mut [u8], dib_w: u32, rows: usize, at: (usize, usize)) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the CPU supports AVX2 (checked just above).
        unsafe { rgba_into_dib_avx2(src, src_stride, w, h, dib, dib_w, rows, at) };
        return;
    }
    rgba_into_dib_scalar(src, src_stride, w, h, dib, dib_w, rows, at);
}

/// The portable [`rgba_into_dib`] (and the AVX2 version's test oracle).
#[allow(clippy::too_many_arguments)]
pub fn rgba_into_dib_scalar(src: &[u8], src_stride: usize, w: usize, h: usize, dib: &mut [u8], dib_w: u32, rows: usize, (x, y): (usize, usize)) {
    let stride = dib_stride(dib_w);
    for r in 0..h {
        let s = &src[r * src_stride..r * src_stride + w * 4];
        let at = (rows - 1 - (y + r)) * stride + x * 3;
        for (d, p) in dib[at..at + w * 3].chunks_exact_mut(3).zip(s.chunks_exact(4)) {
            d[0] = p[2];
            d[1] = p[1];
            d[2] = p[0];
        }
    }
}

/// [`rgba_into_dib`] 8 pixels at a time: one 32-byte load, a byte shuffle
/// per 128-bit lane (RGBA -> BGR, 12 bytes per lane), the two lanes joined
/// with a dword permute, a 24-byte store; the row's tail as the scalar code.
/// Same bounds checks as the scalar code (the slices are cut first).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
fn rgba_into_dib_avx2(src: &[u8], src_stride: usize, w: usize, h: usize, dib: &mut [u8], dib_w: u32, rows: usize, (x, y): (usize, usize)) {
    use std::arch::x86_64::*;
    let stride = dib_stride(dib_w);
    #[rustfmt::skip]
    let shuffle = _mm256_setr_epi8(
        2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1,
        2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1,
    );
    let join = _mm256_setr_epi32(0, 1, 2, 4, 5, 6, 7, 7);
    for r in 0..h {
        let s = &src[r * src_stride..r * src_stride + w * 4];
        let at = (rows - 1 - (y + r)) * stride + x * 3;
        let d = &mut dib[at..at + w * 3];
        let blocks = w / 8;
        for i in 0..blocks {
            let p = &s[i * 32..i * 32 + 32];
            let o = &mut d[i * 24..i * 24 + 24];
            // SAFETY: `p` has 32 bytes and `o` 24 (cut above); unaligned
            // loads and stores.
            unsafe {
                let v = _mm256_loadu_si256(p.as_ptr().cast());
                let bgr = _mm256_permutevar8x32_epi32(_mm256_shuffle_epi8(v, shuffle), join);
                _mm_storeu_si128(o.as_mut_ptr().cast(), _mm256_castsi256_si128(bgr));
                _mm_storel_epi64(o.as_mut_ptr().add(16).cast(), _mm256_extracti128_si256::<1>(bgr));
            }
        }
        for (d, p) in d[blocks * 24..].as_chunks_mut::<3>().0.iter_mut().zip(s[blocks * 32..].as_chunks::<4>().0) {
            *d = [p[2], p[1], p[0]];
        }
    }
}

#[cfg(test)]
mod dib_dispatch_tests {
    use super::*;

    /// The dispatched copy (AVX2 where available) equals the scalar one on
    /// random pixels, odd widths (tails of 0..7 pixels), offsets and
    /// padded strides; the bytes around the target stay untouched.
    #[test]
    fn avx2_copy_matches_the_scalar_one() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for w in [1usize, 2, 7, 8, 9, 15, 16, 17, 31, 33, 64, 100, 257] {
            for (h, x, y, extra) in [(1usize, 0usize, 0usize, 0usize), (3, 1, 2, 5), (5, 3, 0, 1)] {
                let src_stride = w * 4 + extra * 4;
                let src: Vec<u8> = (0..src_stride * h).map(|_| rnd() as u8).collect();
                let dib_w = (x + w + extra) as u32;
                let rows = y + h + 1;
                let fill: Vec<u8> = (0..dib_stride(dib_w) * rows).map(|_| rnd() as u8).collect();
                let (mut a, mut b) = (fill.clone(), fill);
                rgba_into_dib(&src, src_stride, w, h, &mut a, dib_w, rows, (x, y));
                rgba_into_dib_scalar(&src, src_stride, w, h, &mut b, dib_w, rows, (x, y));
                assert_eq!(a, b, "w {w} h {h} at ({x}, {y})");
            }
        }
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // Also call the AVX2 version directly (the dispatch might change).
            let src: Vec<u8> = (0..4 * 4 * 19).map(|_| rnd() as u8).collect();
            let (mut a, mut b) = (vec![7u8; dib_stride(19) * 4], vec![7u8; dib_stride(19) * 4]);
            // SAFETY: AVX2 is there.
            unsafe { rgba_into_dib_avx2(&src, 19 * 4, 19, 4, &mut a, 19, 4, (0, 0)) };
            rgba_into_dib_scalar(&src, 19 * 4, 19, 4, &mut b, 19, 4, (0, 0));
            assert_eq!(a, b);
        }
    }
}

/// Counters of one page, for the log and `--print-test`.
#[derive(Debug, Clone, Copy, Default)]
pub struct RasterStats {
    pub bands: u32,
    pub renders: u32,
    pub encode: Duration,
    pub gpu: Duration,
}

/// Where a render goes: a band of `rows` rows, `width` pixels wide.
struct Dest<'a> {
    dib: &'a mut [u8],
    width: u32,
    rows: u32,
    /// Raster row of the band's first row.
    y0: u32,
    /// Raster column of the band's first column (0 for bands; regions of
    /// vector output start anywhere).
    x0: u32,
}

pub struct Rasterizer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    /// Render targets by size (the last strip and split ones differ).
    targets: Vec<(u32, u32, wgpu::Texture, wgpu::TextureView)>,
    readback: Option<wgpu::Buffer>,
    /// The device's largest texture side.
    max_dim: u32,
    /// The device of its own reported an error or was lost.
    broken: Arc<AtomicBool>,
    /// What 100 % K renders as (measured once, `calibrate`).
    k100: Option<[u8; 3]>,
    /// Colour fix applied to every band.
    pub fix: ColorFix,
}

/// The renderer kept between jobs (and shared with previews).
static CACHE: Mutex<Option<Rasterizer>> = Mutex::new(None);

/// Run `f` with the kept rasterizer, made on `gpu`'s adapter when there is
/// none (or the kept one broke). One user at a time; the targets are freed
/// afterwards.
pub fn with_cached<T>(gpu: &Gpu, f: impl FnOnce(&mut Rasterizer) -> Result<T, PrintError>) -> Result<T, PrintError> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.as_ref().is_some_and(|r| r.broken.load(Ordering::Relaxed)) {
        *cache = None;
    }
    if cache.is_none() {
        *cache = Some(Rasterizer::new(gpu)?);
    }
    let r = cache.as_mut().unwrap();
    r.fix = ColorFix::none();
    let out = f(r);
    r.release();
    if r.broken.load(Ordering::Relaxed) {
        *cache = None;
    }
    out
}

impl Rasterizer {
    /// A renderer on a device of its own on `gpu`'s adapter (the shared
    /// device if that cannot be made).
    pub fn new(gpu: &Gpu) -> Result<Self, PrintError> {
        let t0 = Instant::now();
        let broken = Arc::new(AtomicBool::new(false));
        let desc = wgpu::DeviceDescriptor {
            label: Some("pdfrust print"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits { max_texture_dimension_2d: gpu.device.limits().max_texture_dimension_2d, ..wgpu::Limits::default() },
            // Small memory blocks, as the view's device (wgpu's default
            // reserves 192 MB at once, kept with this renderer between jobs).
            memory_hints: pdfrust_render::memory_hints(),
            ..Default::default()
        };
        let (device, queue) = match pollster::block_on(gpu.adapter.request_device(&desc)) {
            Ok((d, q)) => {
                let b = broken.clone();
                d.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
                    log::warn!("print GPU: {e}");
                    b.store(true, Ordering::Relaxed);
                }));
                let b = broken.clone();
                d.set_device_lost_callback(move |_, msg| {
                    log::warn!("print GPU lost: {msg}");
                    b.store(true, Ordering::Relaxed);
                });
                (d, q)
            }
            Err(e) => {
                log::warn!("print: no device of its own ({e}); sharing the view's");
                (gpu.device.clone(), gpu.queue.clone())
            }
        };
        let renderer = Renderer::new(
            &device,
            // Four compile threads: as fast as all cores, a lower memory peak
            // (`pdfrust-render`'s raster thread does the same).
            RendererOptions {
                use_cpu: false,
                antialiasing_support: AaSupport::area_only(),
                num_init_threads: std::num::NonZeroUsize::new(4),
                pipeline_cache: None,
            },
        )
        .map_err(|e| PrintError::Failed(format!("Vello: {e}")))?;
        log::info!("print: Vello renderer ready in {:.0} ms", t0.elapsed().as_secs_f64() * 1e3);
        let max_dim = device.limits().max_texture_dimension_2d.max(256);
        Ok(Self { device, queue, renderer, targets: Vec::new(), readback: None, max_dim, broken, k100: None, fix: ColorFix::none() })
    }

    /// Free the render targets and the readback buffer (kept during a job).
    pub fn release(&mut self) {
        self.targets.clear();
        self.readback = None;
    }

    /// What 100 % K (DeviceCMYK `0 0 0 1`) renders as: one small page is
    /// rendered once and measured.
    pub fn k100(&mut self) -> [u8; 3] {
        if let Some(k) = self.k100 {
            return k;
        }
        let k = self.calibrate().unwrap_or(K100_FALLBACK);
        log::info!("print: 100 % K renders as {k:?}");
        self.k100 = Some(k);
        k
    }

    fn calibrate(&mut self) -> Option<[u8; 3]> {
        // Set first: the calibration render must not ask for it again.
        self.k100 = Some(K100_FALLBACK);
        let pdf = one_page_pdf("0 0 0 1 k 0 0 8 8 re f", 8, 8);
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(pdf)).ok()?;
        let list = doc.load_page_list(0).ok()?;
        let paper = super::layout::Paper { dpi: (72.0, 72.0), size: (8, 8), offset: (0, 0), printable: (8, 8) };
        let opts = super::layout::Options { auto_rotate: false, ..Default::default() };
        let p = super::layout::place_with(pdfrust_core::kurbo::Size::new(8.0, 8.0), &paper, &opts, 72.0, 1e9)?;
        let fix = std::mem::replace(&mut self.fix, ColorFix::none());
        let mut px = None;
        let r = self.page(&list, &p, Banding { rows: 8, strip: 8 }, false, &|| false, &mut |b: &Band| {
            px = Some(b.rgb(4, 4));
            Ok(())
        });
        self.fix = fix;
        r.ok()?;
        px.filter(|p| p.iter().all(|&c| c < 128))
    }

    fn target(&mut self, w: u32, h: u32) -> usize {
        if let Some(i) = self.targets.iter().position(|t| t.0 == w && t.1 == h) {
            return i;
        }
        if self.targets.len() >= 4 {
            self.targets.remove(0);
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pdfrust print"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.targets.push((w, h, texture, view));
        self.targets.len() - 1
    }

    /// Render `scene` on white into a `w x h` target and copy it into the
    /// band at raster pixel `(x, y)`.
    fn render(&mut self, scene: &Scene, w: u32, h: u32, out: &mut Dest, (x, y): (u32, u32)) -> Result<(), PrintError> {
        let i = self.target(w, h);
        let params = RenderParams { base_color: Color::WHITE, width: w, height: h, antialiasing_method: AaConfig::Area };
        self.renderer
            .render_to_texture(&self.device, &self.queue, scene, &self.targets[i].3, &params)
            .map_err(|e| PrintError::Failed(format!("Vello: {e}")))?;
        let padded = (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let size = padded as u64 * h as u64;
        if self.readback.as_ref().is_none_or(|b| b.size() < size) {
            self.readback = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pdfrust print readback"),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }));
        }
        let buffer = self.readback.as_ref().unwrap();
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pdfrust print") });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &self.targets[i].2, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = buffer.slice(..size);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        // Polled, not waited for: a wait holds the device's fence while it
        // lasts (on a shared device, the view could not submit meanwhile).
        let t0 = Instant::now();
        let mapped = loop {
            self.device.poll(wgpu::PollType::Poll).map_err(|e| PrintError::Failed(format!("GPU: {e}")))?;
            match rx.try_recv() {
                Ok(r) => break r,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Err(PrintError::Failed("GPU: readback lost".into())),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            if self.broken.load(Ordering::Relaxed) || t0.elapsed() > GPU_TIMEOUT {
                self.broken.store(true, Ordering::Relaxed);
                return Err(PrintError::Failed("GPU: the device stopped responding".into()));
            }
            std::thread::sleep(Duration::from_micros(500));
        };
        mapped.map_err(|e| PrintError::Failed(format!("GPU: {e}")))?;
        {
            let data = slice.get_mapped_range().map_err(|e| PrintError::Failed(format!("GPU: {e}")))?;
            rgba_into_dib(&data, padded as usize, w as usize, h as usize, out.dib, out.width, out.rows as usize, ((x - out.x0) as usize, (y - out.y0) as usize));
        }
        buffer.unmap();
        Ok(())
    }

    /// Render raster rectangle `(x0, y0, w, h)` of the page under
    /// `page_to_raster` into the band, halving it while it would overflow
    /// Vello.
    fn rect(&mut self, list: &PageList, page_to_raster: Affine, (x0, y0, w, h): (u32, u32, u32, u32), out: &mut Dest, st: &mut RasterStats) -> Result<(), PrintError> {
        let target = Rect::new(x0 as f64, y0 as f64, (x0 + w) as f64, (y0 + h) as f64);
        let region = page_to_raster.inverse().transform_rect_bbox(target);
        let transform = Affine::translate((-(x0 as f64), -(y0 as f64))) * page_to_raster;
        // Vello 0.12 cannot render targets of more than 256 bins (vello#680).
        // Nor can a texture exceed the device's limit (a banner at 300 dpi).
        let too_big = w.div_ceil(256) * h.div_ceil(256) > 256 || w > self.max_dim || h > self.max_dim;
        if too_big || ((w > 32 || h > 32) && !list.region_cost(region, transform).fits_vello()) {
            // Rows are halved first: the rendering of text depends slightly
            // (up to ~20 levels on glyph stems) on the horizontal offset of
            // the target, not on the vertical one, so a page cut only into
            // rows equals the page rendered in one piece. Columns are cut
            // only when a strip of 16 rows (or the bin limit) requires it.
            let split_rows = if too_big { w.div_ceil(256) <= 256 && w <= self.max_dim && h > 1 } else { h > 16 };
            if !split_rows {
                let a = w / 2;
                self.rect(list, page_to_raster, (x0, y0, a, h), out, st)?;
                self.rect(list, page_to_raster, (x0 + a, y0, w - a, h), out, st)?;
            } else {
                let a = h / 2;
                self.rect(list, page_to_raster, (x0, y0, w, a), out, st)?;
                self.rect(list, page_to_raster, (x0, y0 + a, w, h - a), out, st)?;
            }
            return Ok(());
        }
        let t0 = Instant::now();
        let mut scene = Scene::new();
        list.encode_region_stats(&mut scene, region, transform);
        st.encode += t0.elapsed();
        let t1 = Instant::now();
        self.render(&scene, w, h, out, (x0, y0))?;
        st.gpu += t1.elapsed();
        st.renders += 1;
        Ok(())
    }

    /// Rasterize a placed page band by band; `sink` gets each band (and may
    /// fail, e.g. when the printer refuses it). `cancelled` is asked between
    /// strips.
    pub fn page(
        &mut self,
        list: &PageList,
        p: &Placement,
        banding: Banding,
        border: bool,
        cancelled: &dyn Fn() -> bool,
        sink: &mut dyn FnMut(&Band) -> Result<(), PrintError>,
    ) -> Result<RasterStats, PrintError> {
        let (w, h) = p.raster;
        let rows = banding.rows.clamp(1, h.max(1));
        let strip = banding.strip.max(1);
        let stride = dib_stride(w);
        if self.fix.black.is_some() {
            let k = self.k100();
            self.fix.black = Some(k);
        }
        let mut buf = vec![0u8; stride * rows as usize];
        let mut st = RasterStats::default();
        let mut y0 = 0;
        while y0 < h {
            let bh = rows.min(h - y0);
            let mut dest = Dest { dib: &mut buf[..stride * bh as usize], width: w, rows: bh, y0, x0: 0 };
            let mut cy = y0;
            while cy < y0 + bh {
                if cancelled() {
                    return Err(PrintError::Cancelled);
                }
                let ch = strip.min(y0 + bh - cy);
                self.rect(list, p.page_to_raster, (0, cy, w, ch), &mut dest, &mut st)?;
                cy += ch;
            }
            let dib = &mut buf[..stride * bh as usize];
            self.fix.dib(dib, w, stride);
            if border {
                draw_border(dib, w, stride, bh, y0 == 0, y0 + bh == h);
            }
            sink(&Band { y0, rows: bh, width: w, dib: &*dib })?;
            st.bands += 1;
            y0 += bh;
        }
        Ok(st)
    }

    /// Rasterize raster rectangle `r` of a placed page (vector output's
    /// regions, `vector.rs`): the same pixels the page's raster has there,
    /// colour-fixed, as a bottom-up 24-bit DIB `r.w()` pixels wide.
    pub fn region(&mut self, list: &PageList, p: &Placement, r: &super::layout::IRect, cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>, PrintError> {
        let (w, h) = (r.w().max(0) as u32, r.h().max(0) as u32);
        let stride = dib_stride(w);
        let mut buf = vec![0u8; stride * h as usize];
        if w == 0 || h == 0 {
            return Ok(buf);
        }
        if self.fix.black.is_some() {
            let k = self.k100();
            self.fix.black = Some(k);
        }
        let mut st = RasterStats::default();
        let strip = (1_300_000 / w.max(1)).clamp(16, 1024);
        let mut dest = Dest { dib: &mut buf, width: w, rows: h, y0: r.y0 as u32, x0: r.x0 as u32 };
        let mut cy = r.y0 as u32;
        let y1 = r.y1 as u32;
        while cy < y1 {
            if cancelled() {
                return Err(PrintError::Cancelled);
            }
            let ch = strip.min(y1 - cy);
            self.rect(list, p.page_to_raster, (r.x0 as u32, cy, w, ch), &mut dest, &mut st)?;
            cy += ch;
        }
        self.fix.dib(&mut buf, w, stride);
        Ok(buf)
    }

    /// The colour fix with the measured 100 % K (vector output fixes its
    /// colours with it, as bands are fixed).
    pub fn measured_fix(&mut self) -> ColorFix {
        let mut f = self.fix;
        if f.black.is_some() {
            f.black = Some(self.k100());
        }
        f
    }
}

/// A thin grey frame on the edges of a page's raster (n-up borders): the
/// first and last column of every row, the first row of the page and its
/// last one.
fn draw_border(dib: &mut [u8], width: u32, stride: usize, rows: u32, top: bool, bottom: bool) {
    const GREY: u8 = 96;
    let w = width as usize;
    if w == 0 || rows == 0 {
        return;
    }
    for r in 0..rows as usize {
        let row = &mut dib[r * stride..r * stride + w * 3];
        row[..3].fill(GREY);
        row[(w - 1) * 3..].fill(GREY);
    }
    // Bottom-up: the band's top row is the last one in memory.
    if top {
        let r = rows as usize - 1;
        dib[r * stride..r * stride + w * 3].fill(GREY);
    }
    if bottom {
        dib[..w * 3].fill(GREY);
    }
}

/// A one-page PDF with `content` (calibration, tests).
pub fn one_page_pdf(content: &str, w: u32, h: u32) -> Vec<u8> {
    one_page_pdf_with(content, w, h, "")
}

/// [`one_page_pdf`] with `extra` entries in the page dictionary (such as
/// `/UserUnit 2`).
pub fn one_page_pdf_with(content: &str, w: u32, h: u32, extra: &str) -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] {extra} /Contents 4 0 R >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borders_frame_the_page() {
        // 3 x 3 pixels in two bands (rows 0-1, row 2), white.
        let stride = dib_stride(3);
        let mut top = vec![255u8; stride * 2];
        draw_border(&mut top, 3, stride, 2, true, false);
        let band = Band { y0: 0, rows: 2, width: 3, dib: &top };
        assert_eq!(band.rgb(1, 0), [96, 96, 96], "top row");
        assert_eq!(band.rgb(1, 1), [255, 255, 255], "inside");
        assert_eq!(band.rgb(0, 1), [96, 96, 96], "left column");
        assert_eq!(band.rgb(2, 1), [96, 96, 96], "right column");
        let mut last = vec![255u8; stride];
        draw_border(&mut last, 3, stride, 1, false, true);
        assert_eq!(Band { y0: 2, rows: 1, width: 3, dib: &last }.rgb(1, 0), [96, 96, 96], "bottom row");
    }

    #[test]
    fn dib_rows_are_bgr_bottom_up_and_padded() {
        // 3 x 2 RGBA pixels into a 3 x 2 DIB: rows of 9 bytes padded to 12.
        let rgba: Vec<u8> = (0..24).collect();
        let mut dib = vec![0u8; dib_stride(3) * 2];
        assert_eq!(dib.len(), 24);
        rgba_into_dib(&rgba, 12, 3, 2, &mut dib, 3, 2, (0, 0));
        // Bottom-up: the DIB's first row is the last one.
        assert_eq!(&dib[0..9], &[14, 13, 12, 18, 17, 16, 22, 21, 20]);
        assert_eq!(&dib[9..12], &[0, 0, 0]);
        assert_eq!(&dib[12..21], &[2, 1, 0, 6, 5, 4, 10, 9, 8]);
        let band = Band { y0: 0, rows: 2, width: 3, dib: &dib };
        assert_eq!(band.rgb(1, 0), [4, 5, 6]);
        assert_eq!(band.rgb(2, 1), [20, 21, 22]);
        // A 1 x 1 piece at (2, 1) of a 4 x 3 DIB.
        let mut dib = vec![0u8; dib_stride(4) * 3];
        rgba_into_dib(&[1, 2, 3, 255], 4, 1, 1, &mut dib, 4, 3, (2, 1));
        let band = Band { y0: 0, rows: 3, width: 4, dib: &dib };
        assert_eq!(band.rgb(2, 1), [1, 2, 3]);
        assert_eq!(dib.iter().filter(|&&b| b != 0).count(), 3);
    }

    #[test]
    fn letter_and_a4_at_600_dpi_are_one_band() {
        for (w, h) in [(5100, 6600), (4960, 7016)] {
            assert_eq!(Banding::for_size(w, h).rows, h);
        }
        // A3 at 600 dpi: bands of ~64 MB.
        let b = Banding::for_size(7016, 9921);
        assert!(b.rows < 9921 && dib_stride(7016) as u64 * b.rows as u64 <= BAND_BYTES);
    }
}
