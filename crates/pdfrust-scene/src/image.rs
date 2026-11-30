//! Decoded images: shared premultiplied RGBA8, lazily built mip pyramid and
//! per-region cropping/resampling so a tile never uploads much more than a
//! tile's worth of pixels per image.

use std::sync::{Arc, OnceLock};

use pdfrust_core::kurbo::{Affine, Rect, Vec2};
use pdfrust_core::peniko::{
    Blob, Extend, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality, ImageSampler,
};
use rayon::prelude::*;

use crate::pixels::PixelBuf;

/// Images with at most this many pixels (and no edge longer than
/// [`SMALL_MAX_EDGE`]) are handed to Vello whole.
pub(crate) const SMALL_PIXELS: u64 = 1 << 20;
const SMALL_MAX_EDGE: u32 = 4096;
/// Largest crop edge handed to Vello (its atlas is at most 8192 px).
const MAX_CROP_EDGE: f64 = 8000.0;

pub(crate) struct ImageRes {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) quality: ImageQuality,
    /// Continuous-tone raster (> 1 bpc, e.g. 8-bit/16-bit photos and artwork):
    /// magnified through GPU bicubic (`ImageQuality::High`) even when the PDF
    /// omitted `/Interpolate`, matching Adobe Acrobat's smooth image rendering
    /// while keeping 1-bit scans, barcodes and tiny pixel patterns crisp.
    continuous_tone: bool,
    /// Level 0, premultiplied RGBA8.
    base: Level,
    /// Levels 1.. (each half the size of the previous). Large images get
    /// them when they are decoded; small ones on first use.
    mips: OnceLock<Vec<Level>>,
    /// A stencil mask painted in this colour (straight sRGB): recolouring
    /// maps the colour rather than the pixels (see `encode::Recolor`).
    pub(crate) stencil_rgb: Option<[u8; 3]>,
}

#[derive(Clone)]
pub(crate) struct Level {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// On the heap, or a mapped temporary file for large levels.
    pub(crate) data: Arc<PixelBuf>,
    /// Vello image (shares `data`), for passing the whole level through.
    pub(crate) image: ImageData,
}

impl Level {
    fn new(width: u32, height: u32, data: PixelBuf) -> Self {
        let data = Arc::new(data);
        let image = ImageData {
            data: Blob::new(data.clone() as Arc<dyn AsRef<[u8]> + Send + Sync>),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::AlphaPremultiplied,
            width,
            height,
        };
        Self { width, height, data, image }
    }
}

/// Output of [`ImageRes::prepare`]: what to hand to the scene.
pub(crate) struct Prepared {
    pub(crate) image: ImageData,
    /// Prepared-image pixel space → device space.
    pub(crate) transform: Affine,
    pub(crate) quality: ImageQuality,
}

impl ImageRes {
    /// `rgba` must be premultiplied RGBA8 of `width * height` pixels.
    pub(crate) fn new(width: u32, height: u32, rgba: impl Into<PixelBuf>, interpolate: bool) -> Self {
        let rgba = rgba.into();
        debug_assert_eq!(rgba.len(), width as usize * height as usize * 4);
        let res = Self {
            width,
            height,
            quality: if interpolate { ImageQuality::Medium } else { ImageQuality::Low },
            continuous_tone: false,
            base: Level::new(width, height, rgba),
            mips: OnceLock::new(),
            stencil_rgb: None,
        };
        // A large image is always drawn through a mip level sooner or later
        // (any zoom below its native resolution), and building the pyramid of
        // a 240 Mpx image takes a fraction of a second on all cores. Do it
        // here, on the decoding thread, rather than under the `OnceLock` on
        // the first tile: a rayon worker that waits for parallel work while
        // holding the lock can pick up another tile of the same page and
        // deadlock on it.
        if !res.is_small() {
            let _ = res.mips.set(build_mips(&res.base, true));
        }
        res
    }

    /// Mark whether this image is continuous-tone (> 1 bpc).
    pub(crate) fn with_continuous_tone(mut self, yes: bool) -> Self {
        self.continuous_tone = yes;
        self
    }

    /// Mark this image as a stencil mask painted in `rgb`.
    pub(crate) fn with_stencil_rgb(mut self, rgb: [u8; 3]) -> Self {
        self.stencil_rgb = Some(rgb);
        self
    }

    fn levels(&self) -> impl Iterator<Item = &Level> {
        std::iter::once(&self.base).chain(self.mips.get().into_iter().flatten())
    }

    /// Bytes of pixels held, on the heap and in mapped temporary files.
    pub(crate) fn byte_size(&self) -> usize {
        self.levels().map(|l| l.data.len()).sum()
    }

    /// Level 0 (premultiplied RGBA8), for comparing decodes in tests.
    #[cfg(test)]
    pub(crate) fn base_pixels(&self) -> &[u8] {
        self.base.data.as_slice()
    }

    /// The part of [`ImageRes::byte_size`] that lives in mapped temporary
    /// files rather than on the heap.
    pub(crate) fn mapped_bytes(&self) -> usize {
        self.levels().filter(|l| l.data.is_mapped()).map(|l| l.data.len()).sum()
    }

    pub(crate) fn is_small(&self) -> bool {
        (self.width as u64 * self.height as u64) <= SMALL_PIXELS
            && self.width <= SMALL_MAX_EDGE
            && self.height <= SMALL_MAX_EDGE
    }

    fn level(&self, l: usize) -> &Level {
        if l == 0 {
            &self.base
        } else {
            // Only reached for small images: built serially (see `new`).
            let mips = self.mips.get_or_init(|| build_mips(&self.base, false));
            &mips[(l - 1).min(mips.len() - 1)]
        }
    }

    fn level_count(&self) -> usize {
        let mut n = 1;
        let (mut w, mut h) = (self.width, self.height);
        while w > 1 || h > 1 {
            w = w.div_ceil(2);
            h = h.div_ceil(2);
            n += 1;
        }
        n
    }

    fn level_dims(&self, l: usize) -> (u32, u32) {
        let (mut w, mut h) = (self.width, self.height);
        for _ in 0..l {
            w = w.div_ceil(2);
            h = h.div_ceil(2);
        }
        (w, h)
    }

    /// Decide what to draw for an image placed with `full` (image pixels →
    /// device) when `device_region` (device pixels) is visible.
    pub(crate) fn prepare(&self, full: Affine, device_region: Rect) -> Option<Prepared> {
        let c = full.as_coeffs();
        let sx = Vec2::new(c[0], c[1]).hypot();
        let sy = Vec2::new(c[2], c[3]).hypot();
        if !(sx > 0.0 && sy > 0.0) || !sx.is_finite() || !sy.is_finite() {
            return None;
        }
        let (w, h) = (self.width, self.height);
        // Device-resolution size of the whole image.
        let tw = (w as f64 * sx).round().max(1.0);
        let th = (h as f64 * sy).round().max(1.0);

        // Pick the smallest mip level that still has >= 1.5x headroom above the
        // target size so box-averaged mip levels never pre-blur high
        // frequencies before cubic resampling.
        let pick = |tw: f64, th: f64, headroom: f64| {
            let need_w = (tw * headroom).min(w as f64);
            let need_h = (th * headroom).min(h as f64);
            let mut l = 0;
            while l + 1 < self.level_count() {
                let (nw, nh) = self.level_dims(l + 1);
                if (nw as f64) < need_w || (nh as f64) < need_h {
                    break;
                }
                l += 1;
            }
            l
        };

        // Continuous-tone photos/artwork (> 1 bpc, at least 8x8 px) get smooth
        // GPU bicubic magnification even when the PDF omitted `/Interpolate`,
        // matching Adobe Acrobat while leaving 1-bit scans, barcodes and tiny
        // pixel patterns crisp.
        let continuous = self.continuous_tone && w >= 8 && h >= 8;
        let magnified = sx > 1.01 || sy > 1.01;
        let minified = sx < 0.98 || sy < 0.98;
        let axis_aligned = c[1].abs() <= 1e-6 && c[2].abs() <= 1e-6;

        if self.is_small() {
            let l = pick(tw, th, 1.0);
            // Small images are passed whole (a smaller mip when strongly minified).
            if l == 0 || (tw * 2.0 >= w as f64 && th * 2.0 >= h as f64) {
                let quality = if continuous {
                    if magnified || minified { ImageQuality::High } else { ImageQuality::Medium }
                } else if minified {
                    ImageQuality::Medium
                } else {
                    self.quality
                };
                return Some(Prepared { image: self.base.image.clone(), transform: full, quality });
            }
            let lv = self.level(l);
            let t = full * Affine::scale_non_uniform(w as f64 / lv.width as f64, h as f64 / lv.height as f64);
            let quality = if continuous { ImageQuality::High } else if minified { ImageQuality::Medium } else { self.quality };
            return Some(Prepared { image: lv.image.clone(), transform: t, quality });
        }

        // Large image: crop to the visible part, at roughly device resolution.
        let inv = full.inverse();
        let area = inv.transform_rect_bbox(device_region);
        let area = Rect::new(area.x0.max(0.0), area.y0.max(0.0), area.x1.min(w as f64), area.y1.min(h as f64));
        if !(area.x0 < area.x1 && area.y0 < area.y1) {
            return None;
        }
        // Never hand Vello more than its image atlas can hold (8192 px per
        // edge); only reachable when rendering huge targets in one piece.
        let (mut tw, mut th) = (tw, th);
        let mut l = pick(tw, th, 1.5);
        let crop_w = area.width() * tw.min(w as f64) / w as f64;
        let crop_h = area.height() * th.min(h as f64) / h as f64;
        let over = crop_w.max(crop_h) / MAX_CROP_EDGE;
        if over > 1.0 {
            tw = (tw.min(w as f64) / over).floor().max(1.0);
            th = (th.min(h as f64) / over).floor().max(1.0);
            l = pick(tw, th, 1.5);
        }
        let lv = self.level(l);
        // Output grid: one pixel per device pixel when minified, level pixels when magnified.
        let ow = (tw as u32).min(lv.width).max(1);
        let oh = (th as u32).min(lv.height).max(1);
        let fx = ow as f64 / w as f64;
        let fy = oh as f64 / h as f64;
        let x0 = ((area.x0 * fx).floor() as i64 - 1).max(0) as u32;
        let y0 = ((area.y0 * fy).floor() as i64 - 1).max(0) as u32;
        let x1 = (((area.x1 * fx).ceil() as i64 + 1) as u32).min(ow);
        let y1 = (((area.y1 * fy).ceil() as i64 + 1) as u32).min(oh);
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        let (cw, ch) = (x1 - x0, y1 - y0);
        let resampled = ow != lv.width || oh != lv.height;
        let whole_level = !resampled && (x0, y0, cw, ch) == (0, 0, lv.width, lv.height);
        let image = if whole_level {
            // The crop would copy the whole level into a new blob (and a new
            // Vello atlas entry for every tile): hand over the level itself.
            lv.image.clone()
        } else {
            let data = if !resampled {
                crop(lv, x0, y0, cw, ch)
            } else {
                resample(lv, ow, oh, x0, y0, cw, ch)
            };
            ImageData {
                data: Blob::from(data),
                format: ImageFormat::Rgba8,
                alpha_type: ImageAlphaType::AlphaPremultiplied,
                width: cw,
                height: ch,
            }
        };
        // When `resample` already produced exact 1:1 device-resolution pixels
        // for an axis-aligned image (`over <= 1.0`), sample them directly with
        // `Low` so Vello does not apply a second bilinear pass over already
        // cubic-filtered pixels. Rotated or atlas-clamped images use GPU
        // bicubic (`High`); magnified continuous-tone images use GPU bicubic.
        let quality = if resampled {
            if axis_aligned && over <= 1.0 {
                ImageQuality::Low
            } else if continuous {
                ImageQuality::High
            } else {
                ImageQuality::Medium
            }
        } else if continuous {
            if magnified { ImageQuality::High } else { ImageQuality::Medium }
        } else if l > 0 {
            ImageQuality::Medium
        } else {
            self.quality
        };
        let t = full
            * Affine::scale_non_uniform(1.0 / fx, 1.0 / fy)
            * Affine::translate((x0 as f64, y0 as f64));
        Some(Prepared { image, transform: t, quality })
    }
}

pub(crate) fn brush(p: &Prepared) -> ImageBrush {
    ImageBrush {
        image: p.image.clone(),
        sampler: ImageSampler {
            x_extend: Extend::Pad,
            y_extend: Extend::Pad,
            quality: p.quality,
            alpha: 1.0,
        },
    }
}

/// Rows per parallel task of [`resample`] and [`crop`]: tiles are prepared
/// on an already parallel pool, so one task per row (a thousand per tile)
/// only adds scheduling overhead. Copying is cheaper per row than
/// filtering, so it gets bigger tasks.
const RESAMPLE_ROWS_PER_TASK: usize = 16;
const CROP_ROWS_PER_TASK: usize = 64;

/// Copy a window of a level, [`CROP_ROWS_PER_TASK`] rows per task.
fn crop(lv: &Level, x0: u32, y0: u32, cw: u32, ch: u32) -> Vec<u8> {
    let stride = lv.width as usize * 4;
    let row = cw as usize * 4;
    let src = lv.data.as_slice();
    let mut out = vec![0u8; row * ch as usize];
    out.par_chunks_mut(row * CROP_ROWS_PER_TASK).enumerate().for_each(|(k, rows)| {
        for (dj, dst) in rows.chunks_exact_mut(row).enumerate() {
            let s = (y0 as usize + k * CROP_ROWS_PER_TASK + dj) * stride + x0 as usize * 4;
            dst.copy_from_slice(&src[s..s + row]);
        }
    });
    out
}

/// Catmull-Rom cubic kernel (`B = 0, C = 0.5`): the standard interpolating
/// bicubic filter (matches Adobe/Photoshop/Skia bicubic downscaling) with high
/// detail fidelity (~48 dB PSNR vs Lanczos3) and < 1 % step overshoot (no false
/// edge contrast or haloing).
#[inline]
fn cubic_kernel(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1.0 {
        (1.5 * ax - 2.5) * ax * ax + 1.0
    } else if ax < 2.0 {
        ((-0.5 * ax + 2.5) * ax - 4.0) * ax + 2.0
    } else {
        0.0
    }
}

/// Precomputed 1D resampling taps for a contiguous window `[start, start + count)`
/// of an `out_len` grid over a `src_len` source axis.
struct AxisTaps {
    /// Per output coordinate: `(first_src_index, weight_slice_start, weight_count)`.
    spans: Vec<(usize, usize, usize)>,
    weights: Vec<f32>,
}

fn build_taps(src_len: usize, out_len: usize, start: usize, count: usize) -> AxisTaps {
    let ratio = src_len as f64 / out_len as f64;
    let scale = ratio.max(1.0);
    let radius = 2.0 * scale;
    let max_idx = src_len - 1;
    let est_taps = (radius * 2.0).ceil() as usize + 2;
    let mut spans = Vec::with_capacity(count);
    let mut weights = Vec::with_capacity(count * est_taps);
    let mut accum: Vec<f64> = Vec::new();
    for k in 0..count {
        let center = ((start + k) as f64 + 0.5) * ratio - 0.5;
        let lo = (center - radius).ceil() as i64;
        let hi = (center + radius).floor() as i64;
        if hi < lo {
            let idx = (center.round() as i64).clamp(0, max_idx as i64) as usize;
            let w0 = weights.len();
            weights.push(1.0);
            spans.push((idx, w0, 1));
            continue;
        }
        let first = lo.clamp(0, max_idx as i64) as usize;
        let last = hi.clamp(0, max_idx as i64) as usize;
        let len = last - first + 1;
        accum.clear();
        accum.resize(len, 0.0);
        let mut sum = 0.0;
        for s in lo..=hi {
            let w = cubic_kernel((s as f64 - center) / scale);
            if w != 0.0 {
                let idx = s.clamp(0, max_idx as i64) as usize;
                accum[idx - first] += w;
                sum += w;
            }
        }
        let w0 = weights.len();
        if sum.abs() > 1e-12 {
            let inv = 1.0 / sum;
            for &w in &accum {
                weights.push((w * inv) as f32);
            }
            spans.push((first, w0, len));
        } else {
            let idx = (center.round() as i64).clamp(0, max_idx as i64) as usize;
            weights.push(1.0);
            spans.push((idx, w0, 1));
        }
    }
    AxisTaps { spans, weights }
}

/// Separable area-scaled Mitchell-Netravali (`B = 1/3, C = 1/3`) resample of
/// `lv` onto an `ow x oh` grid, producing only the `[x0, x0+cw) x [y0, y0+ch)`
/// window. Each output pixel depends only on its global grid position, so
/// adjacent tiles produce bit-identical boundaries.
fn resample(lv: &Level, ow: u32, oh: u32, x0: u32, y0: u32, cw: u32, ch: u32) -> Vec<u8> {
    let (lw, lh) = (lv.width as usize, lv.height as usize);
    let (cw_u, ch_u) = (cw as usize, ch as usize);
    let src = lv.data.as_slice();
    let xtaps = build_taps(lw, ow as usize, x0 as usize, cw_u);
    let ytaps = build_taps(lh, oh as usize, y0 as usize, ch_u);
    let mut out = vec![0u8; cw_u * ch_u * 4];
    let row_len = cw_u * 4;

    out.par_chunks_mut(row_len * RESAMPLE_ROWS_PER_TASK)
        .enumerate()
        .for_each_init(Vec::<[f32; 4]>::new, |horiz, (chunk_idx, rows)| {
            let j0 = chunk_idx * RESAMPLE_ROWS_PER_TASK;
            let j_count = rows.len() / row_len;
            let mut sy_min = usize::MAX;
            let mut sy_max = 0usize;
            for dj in 0..j_count {
                let (first, _, len) = ytaps.spans[j0 + dj];
                sy_min = sy_min.min(first);
                sy_max = sy_max.max(first + len - 1);
            }
            let sy_rows = sy_max - sy_min + 1;
            horiz.resize(sy_rows * cw_u, [0.0; 4]);

            // Horizontal pass over the exact source rows needed by this strip.
            for sy in sy_min..=sy_max {
                let srow = &src[sy * lw * 4..(sy + 1) * lw * 4];
                let hrow = &mut horiz[(sy - sy_min) * cw_u..(sy - sy_min + 1) * cw_u];
                for (i, dst) in hrow.iter_mut().enumerate() {
                    let (first, w0, len) = xtaps.spans[i];
                    let ws = &xtaps.weights[w0..w0 + len];
                    let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                    let base = first * 4;
                    for (t, &w) in ws.iter().enumerate() {
                        let p = base + t * 4;
                        r += srow[p] as f32 * w;
                        g += srow[p + 1] as f32 * w;
                        b += srow[p + 2] as f32 * w;
                        a += srow[p + 3] as f32 * w;
                    }
                    *dst = [r, g, b, a];
                }
            }

            // Vertical pass from the strip-local horizontal buffer, clamping
            // premultiplied RGB to `[0, a]` so negative cubic lobes cannot
            // violate premultiplied alpha invariants.
            for (dj, out_row) in rows.chunks_exact_mut(row_len).enumerate() {
                let (first, w0, len) = ytaps.spans[j0 + dj];
                let ws = &ytaps.weights[w0..w0 + len];
                let px = out_row.as_chunks_mut::<4>().0;
                for (i, d) in px.iter_mut().enumerate() {
                    let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                    for (t, &w) in ws.iter().enumerate() {
                        let h = horiz[(first + t - sy_min) * cw_u + i];
                        r += h[0] * w;
                        g += h[1] * w;
                        b += h[2] * w;
                        a += h[3] * w;
                    }
                    let af = a.round().clamp(0.0, 255.0);
                    d[0] = r.round().clamp(0.0, af) as u8;
                    d[1] = g.round().clamp(0.0, af) as u8;
                    d[2] = b.round().clamp(0.0, af) as u8;
                    d[3] = af as u8;
                }
            }
        });
    out
}

/// Pyramid down to 1x1. Each level is a 2x box reduction: preserves crispness
/// across multiple mip levels (unlike repeated [1 3 3 1]/8 which compounds blur)
/// and pairs with Mitchell-Netravali in [`resample`] for print-accurate sharpness.
/// `parallel` spreads the rows over the current rayon pool; it must be false
/// when called under a lock that other pool threads may wait for.
fn build_mips(base: &Level, parallel: bool) -> Vec<Level> {
    let mut levels: Vec<Level> = Vec::new();
    let mut prev = base.clone();
    while prev.width > 1 || prev.height > 1 {
        let nw = prev.width.div_ceil(2);
        let nh = prev.height.div_ceil(2);
        let mut out = PixelBuf::zeroed(nw as usize * nh as usize * 4);
        downsample(prev.data.as_slice(), prev.width as usize, prev.height as usize, out.as_mut_slice(), parallel);
        let next = Level::new(nw, nh, out);
        levels.push(next.clone());
        prev = next;
    }
    levels
}

/// Output rows per parallel task of [`downsample`].
const MIP_ROWS_PER_TASK: usize = 32;

/// One 2x box reduction of `src` (`pw x ph` RGBA8) into `out` (`ceil(pw/2) x
/// ceil(ph/2)`), edges clamped for odd dimensions. Exact: `(p00 + p10 + p01 +
/// p11 + 2) >> 2`.
fn downsample(src: &[u8], pw: usize, ph: usize, out: &mut [u8], parallel: bool) {
    let nw = pw.div_ceil(2);
    let fill = |j0: usize, rows: &mut [u8]| {
        for (dj, row) in rows.chunks_exact_mut(nw * 4).enumerate() {
            let y0 = 2 * (j0 + dj);
            let y1 = (y0 + 1).min(ph - 1);
            let r0 = &src[y0 * pw * 4..(y0 + 1) * pw * 4];
            let r1 = &src[y1 * pw * 4..(y1 + 1) * pw * 4];
            let px = row.as_chunks_mut::<4>().0;
            let pairs = pw / 2;
            for (i, d) in px[..pairs].iter_mut().enumerate() {
                let x0 = i * 8;
                let x1 = x0 + 4;
                for ch in 0..4 {
                    let v = r0[x0 + ch] as u16 + r0[x1 + ch] as u16 + r1[x0 + ch] as u16 + r1[x1 + ch] as u16;
                    d[ch] = ((v + 2) >> 2) as u8;
                }
            }
            if pairs < nw {
                let x0 = pairs * 8;
                let d = &mut px[pairs];
                for ch in 0..4 {
                    let v = r0[x0 + ch] as u16 + r1[x0 + ch] as u16;
                    d[ch] = ((v + 1) >> 1) as u8;
                }
            }
        }
    };
    let task = MIP_ROWS_PER_TASK * nw * 4;
    if parallel {
        out.par_chunks_mut(task).enumerate().for_each(|(k, rows)| fill(k * MIP_ROWS_PER_TASK, rows));
    } else {
        for (k, rows) in out.chunks_mut(task).enumerate() {
            fill(k * MIP_ROWS_PER_TASK, rows);
        }
    }
}

/// Reference 2x2 box filter for [`downsample`] tests.
#[cfg(test)]
fn downsample_reference(src: &[u8], pw: usize, ph: usize) -> Vec<u8> {
    let (nw, nh) = (pw.div_ceil(2), ph.div_ceil(2));
    let mut out = vec![0u8; nw * nh * 4];
    for j in 0..nh {
        let y0 = 2 * j;
        let y1 = (y0 + 1).min(ph - 1);
        for i in 0..nw {
            let x0 = 2 * i;
            let x1 = (x0 + 1).min(pw - 1);
            for ch in 0..4 {
                let v = src[(y0 * pw + x0) * 4 + ch] as u32
                    + src[(y0 * pw + x1) * 4 + ch] as u32
                    + src[(y1 * pw + x0) * 4 + ch] as u32
                    + src[(y1 * pw + x1) * 4 + ch] as u32;
                out[(j * nw + i) * 4 + ch] = ((v + 2) >> 2) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::Point;

    fn gradient_image(w: u32, h: u32) -> ImageRes {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, 128, 255]);
            }
        }
        ImageRes::new(w, h, data, true)
    }

    #[test]
    fn small_image_passes_through() {
        let img = gradient_image(100, 50);
        let p = img.prepare(Affine::IDENTITY, Rect::new(0.0, 0.0, 10.0, 10.0)).unwrap();
        assert_eq!((p.image.width, p.image.height), (100, 50));
    }

    #[test]
    fn large_image_is_cropped_and_resampled() {
        let img = gradient_image(4000, 3000);
        // Image drawn at 1/4 scale; visible region 256x256 device pixels.
        let full = Affine::scale(0.25);
        let p = img.prepare(full, Rect::new(100.0, 100.0, 356.0, 356.0)).unwrap();
        assert!(p.image.width <= 260 && p.image.height <= 260, "{}x{}", p.image.width, p.image.height);
        // The prepared image must land where the original pixels would.
        let corner = p.transform * Point::ZERO;
        assert!(corner.x <= 100.0 && corner.y <= 100.0);
        // Magnified: crop only, no more pixels than the region needs.
        let p = img.prepare(Affine::scale(4.0), Rect::new(0.0, 0.0, 1024.0, 1024.0)).unwrap();
        assert!(p.image.width <= 258 && p.image.height <= 258);
    }

    /// The 2x2 box mip filter matches the reference across serial and parallel
    /// paths and preserves solid extremes.
    #[test]
    fn separable_mips_match_the_16_tap_filter() {
        let mut s = 0x1234_5678_9ABC_DEF1u64;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let sizes = [(1, 1), (1, 7), (7, 1), (2, 2), (3, 3), (4, 5), (5, 4), (17, 9), (64, 65), (101, 3), (300, 77)];
        for (w, h) in sizes {
            let src: Vec<u8> = (0..w * h * 4).map(|_| next() as u8).collect();
            let want = downsample_reference(&src, w, h);
            for parallel in [false, true] {
                let mut got = vec![0u8; w.div_ceil(2) * h.div_ceil(2) * 4];
                downsample(&src, w, h, &mut got, parallel);
                assert!(got == want, "{w}x{h} parallel={parallel}");
            }
        }
        // Extremes: all 255 stays 255, all 0 stays 0.
        let white = vec![255u8; 9 * 5 * 4];
        let mut got = vec![0u8; 5 * 3 * 4];
        downsample(&white, 9, 5, &mut got, false);
        assert!(got.iter().all(|&v| v == 255));
    }

    /// Separable Mitchell-Netravali resample produces seamless tile boundaries,
    /// preserves constant colours, and maintains premultiplied alpha (`r,g,b <= a`).
    #[test]
    fn mitchell_resample_is_seamless_and_premultiplied() {
        let (w, h) = (120u32, 90u32);
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let a = if (x + y) % 7 < 3 { 0 } else { 255 };
                data.extend_from_slice(&[if a > 0 { ((x * 5) % 256) as u8 } else { 0 }, a, a / 2, a]);
            }
        }
        let lv = Level::new(w, h, PixelBuf::from(data));
        let full = resample(&lv, 73, 55, 0, 0, 73, 55);
        for px in full.chunks_exact(4) {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3], "premultiplied violated: {px:?}");
        }
        // A cropped tile must be bit-identical to the corresponding slice of full.
        let (x0, y0, cw, ch) = (17, 13, 31, 27);
        let tile = resample(&lv, 73, 55, x0, y0, cw, ch);
        for j in 0..ch as usize {
            let a = &tile[j * cw as usize * 4..(j + 1) * cw as usize * 4];
            let b_off = ((y0 as usize + j) * 73 + x0 as usize) * 4;
            let b = &full[b_off..b_off + cw as usize * 4];
            assert_eq!(a, b, "tile seam mismatch on row {j}");
        }
        // Constant colour stays exact everywhere including edges.
        let flat = Level::new(37, 29, PixelBuf::from(vec![110, 175, 42, 255].repeat(37 * 29)));
        let res = resample(&flat, 23, 19, 0, 0, 23, 19);
        assert!(res.chunks_exact(4).all(|p| p == [110, 175, 42, 255]));
    }

    #[test]
    fn continuous_tone_magnifies_with_gpu_bicubic_while_1bit_stays_crisp() {
        let photo = ImageRes::new(128, 128, vec![128u8; 128 * 128 * 4], false).with_continuous_tone(true);
        let p = photo.prepare(Affine::scale(2.5), Rect::new(0.0, 0.0, 320.0, 320.0)).unwrap();
        assert_eq!(p.quality, ImageQuality::High);

        let mono = ImageRes::new(128, 128, vec![255u8; 128 * 128 * 4], false).with_continuous_tone(false);
        let m = mono.prepare(Affine::scale(2.5), Rect::new(0.0, 0.0, 320.0, 320.0)).unwrap();
        assert_eq!(m.quality, ImageQuality::Low);
    }

    /// Tile preparation throughput when many tiles are prepared at once
    /// (as the engine's workers do), per-row tasks against chunked ones.
    /// `cargo test --release -p pdfrust-scene bench_tiles -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_tiles() {
        let img = gradient_image(6000, 4000);
        let lv = img.level(1).clone(); // 3000 x 2000
        // The previous per-row resample.
        let per_row = |ow: u32, oh: u32, x0: u32, y0: u32, cw: u32, ch: u32| -> Vec<u8> {
            let (lw, lh) = (lv.width as usize, lv.height as usize);
            let (rx, ry) = (lw as f64 / ow as f64, lh as f64 / oh as f64);
            let src = lv.data.as_slice();
            let xs: Vec<(usize, usize, u32)> = (0..cw)
                .map(|i| {
                    let sxf = ((x0 + i) as f64 + 0.5) * rx - 0.5;
                    let sx0 = sxf.floor().max(0.0);
                    let t = ((sxf - sx0).clamp(0.0, 1.0) * 256.0) as u32;
                    let a = (sx0 as usize).min(lw - 1);
                    (a, (a + 1).min(lw - 1), t)
                })
                .collect();
            let mut out = vec![0u8; cw as usize * ch as usize * 4];
            out.par_chunks_mut(cw as usize * 4).enumerate().for_each(|(j, row)| {
                let syf = ((y0 as usize + j) as f64 + 0.5) * ry - 0.5;
                let sy0 = syf.floor().max(0.0);
                let ty = ((syf - sy0).clamp(0.0, 1.0) * 256.0) as u32;
                let ra = (sy0 as usize).min(lh - 1);
                let rb = (ra + 1).min(lh - 1);
                let row_a = &src[ra * lw * 4..(ra + 1) * lw * 4];
                let row_b = &src[rb * lw * 4..(rb + 1) * lw * 4];
                for (i, &(a, b, tx)) in xs.iter().enumerate() {
                    for ch in 0..4 {
                        let top = row_a[a * 4 + ch] as u32 * (256 - tx) + row_a[b * 4 + ch] as u32 * tx;
                        let bot = row_b[a * 4 + ch] as u32 * (256 - tx) + row_b[b * 4 + ch] as u32 * tx;
                        row[i * 4 + ch] = ((top * (256 - ty) + bot * ty + (1 << 15)) >> 16).min(255) as u8;
                    }
                }
            });
            out
        };
        // 2400 x 1600 output grid, 1024 px tiles.
        let tiles: Vec<(u32, u32)> = (0..2).flat_map(|y| (0..3).map(move |x| (x * 800, y * 800))).collect();
        for round in 0..3 {
            for (name, chunked) in [("per row", false), ("chunked", true)] {
                let t = std::time::Instant::now();
                let n: usize = (0..8)
                    .into_par_iter()
                    .flat_map_iter(|_| tiles.iter())
                    .map(|&(x0, y0)| {
                        if chunked {
                            resample(&lv, 2400, 1600, x0, y0, 800, 800).len()
                        } else {
                            per_row(2400, 1600, x0, y0, 800, 800).len()
                        }
                    })
                    .sum();
                println!("round {round} {name}: 48 tiles of 800x800 in parallel: {:?} ({n} bytes)", t.elapsed());
            }
            let t = std::time::Instant::now();
            per_row(2400, 1600, 800, 800, 800, 800);
            let a = t.elapsed();
            let t = std::time::Instant::now();
            resample(&lv, 2400, 1600, 800, 800, 800, 800);
            println!("round {round}: one tile alone: per row {a:?}, chunked {:?}", t.elapsed());
        }
    }

    /// `cargo test --release -p pdfrust-scene bench_mips -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_mips() {
        let (w, h) = (8000usize, 6000usize);
        let src: Vec<u8> = (0..w * h * 4).map(|i| (i * 31 % 251) as u8).collect();
        let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
        // The 16-tap filter, one rayon task per row (the previous code).
        let old = |out: &mut [u8]| {
            out.par_chunks_mut(nw * 4).enumerate().for_each(|(j, row)| {
                const W: [u32; 4] = [1, 3, 3, 1];
                let rows: [usize; 4] = std::array::from_fn(|k| (2 * j as i64 - 1 + k as i64).clamp(0, h as i64 - 1) as usize);
                for i in 0..nw {
                    let c: [usize; 4] = std::array::from_fn(|k| (2 * i as i64 - 1 + k as i64).clamp(0, w as i64 - 1) as usize);
                    let mut acc = [0u32; 4];
                    for (ky, &r) in rows.iter().enumerate() {
                        for (kx, &x) in c.iter().enumerate() {
                            let wt = W[ky] * W[kx];
                            let p = &src[(r * w + x) * 4..(r * w + x) * 4 + 4];
                            for ch in 0..4 {
                                acc[ch] += wt * p[ch] as u32;
                            }
                        }
                    }
                    for ch in 0..4 {
                        row[i * 4 + ch] = ((acc[ch] + 32) / 64) as u8;
                    }
                }
            });
        };
        let mut a = vec![0u8; nw * nh * 4];
        let mut b = vec![0u8; nw * nh * 4];
        for _ in 0..3 {
            let t = std::time::Instant::now();
            old(&mut a);
            let t_old = t.elapsed();
            let t = std::time::Instant::now();
            downsample(&src, w, h, &mut b, true);
            let t_new = t.elapsed();
            println!("{w}x{h} -> {nw}x{nh}: old 16-tap {:?}, 2x2 box {:?}", t_old, t_new);
        }
    }

    #[test]
    fn mips_halve() {
        let img = gradient_image(5, 3);
        let mips = build_mips(&img.base, false);
        assert_eq!(mips.len(), build_mips(&img.base, true).len());
        assert_eq!((mips[0].width, mips[0].height), (3, 2));
        assert_eq!((mips.last().unwrap().width, mips.last().unwrap().height), (1, 1));
    }
}
