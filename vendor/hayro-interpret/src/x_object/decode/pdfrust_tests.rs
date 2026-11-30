//! pdfrust: the parallel passes and the fused RGBA path against the
//! original scalar code (copied here from hayro-interpret 0.9.0) and against
//! the composition pdfrust-scene does (`to_image` / `compose_rgba` in
//! crates/pdfrust-scene/src/record.rs, copied here).

use super::image::unpremultiply;
use super::mask::{bilevel_rows, decode_mask_components};
use super::{PARALLEL_MIN_BYTES, decode_8bit_samples, decode_packed_samples, invert_samples};
use crate::font::GlyphRun;
use crate::function::interpolate;
use crate::kurbo::{Affine, BezPath, Rect};
use crate::{
    BlendMode, CacheKey, ClipPath, Context, DeferredImage, Device, DrawMode, DrawProps, Image,
    ImageData, ImageDrawProps, InterpreterCache, InterpreterSettings, LumaData, RasterImage,
    RgbData, SoftMask, interpret_page,
};
use hayro_syntax::Pdf;
use std::sync::Arc;

fn noise(len: usize, seed: u32) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i.wrapping_add(seed).wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect()
}

// ---- the original scalar code --------------------------------------------

fn original_invert(data: &mut [u8]) {
    for value in data {
        *value = 255 - *value;
    }
}

fn original_8bit(data: &[u8], num_components: usize, lut: &[u8]) -> Vec<u8> {
    if num_components == 1 {
        return data.iter().map(|value| lut[*value as usize]).collect();
    }

    let mut buf = Vec::with_capacity(data.len());
    for pixel in data.chunks(num_components) {
        for (component, value) in pixel.iter().enumerate() {
            buf.push(lut[component * 256 + *value as usize]);
        }
    }

    buf
}

fn original_packed(
    data: &[u8],
    width: u32,
    height: u32,
    num_components: usize,
    bits_per_component: u8,
    lut: &[u8],
) -> Vec<u8> {
    let bpc = bits_per_component as usize;
    let samples_per_byte = 8 / bpc;
    let num_values = 1 << bpc;
    let mask = num_values as u8 - 1;
    let row_samples = width as usize * num_components;
    let row_bytes = (row_samples * bpc).div_ceil(8);
    let row_data = |row: usize| data.get(row * row_bytes..).unwrap_or_default();

    if row_samples == 0 {
        return Vec::new();
    }

    if num_components == 1 {
        let mut expanded = [[0_u8; 8]; 256];
        for (byte, samples) in expanded.iter_mut().enumerate() {
            for (i, sample) in samples.iter_mut().take(samples_per_byte).enumerate() {
                let value = (byte >> (8 - bpc * (i + 1))) as u8 & mask;
                *sample = lut[value as usize];
            }
        }

        let mut buf = vec![0; row_samples * height as usize];
        for (index, out) in buf.chunks_exact_mut(row_samples).enumerate() {
            let row = row_data(index);
            match samples_per_byte {
                8 => super::expand_row::<8>(row, out, &expanded),
                4 => super::expand_row::<4>(row, out, &expanded),
                _ => super::expand_row::<2>(row, out, &expanded),
            }
        }

        return buf;
    }

    let mut buf = Vec::with_capacity(row_samples * height as usize);
    for row in 0..height as usize {
        let row = row_data(row);
        let mut component = 0;
        for sample in 0..row_samples {
            let bit = sample * bpc;
            let byte = row.get(bit / 8).copied().unwrap_or(0);
            let value = (byte >> (8 - bpc - bit % 8)) & mask;
            buf.push(lut[component * num_values + value as usize]);
            component += 1;
            if component == num_components {
                component = 0;
            }
        }
    }

    buf
}

fn original_bilevel(data: &[u8], width: usize, height: usize, should_invert: bool) -> Vec<u8> {
    let mut lut = [0_u64; 256];
    for (byte, expanded) in lut.iter_mut().enumerate() {
        let mut pixels = [0; 8];
        for (bit, pixel) in pixels.iter_mut().enumerate() {
            *pixel = if byte & (0x80 >> bit) != 0 { 255 } else { 0 };
        }
        *expanded = u64::from_ne_bytes(pixels);
    }
    let row_bytes = width.div_ceil(8);
    let xor_mask = if should_invert { u64::MAX } else { 0 };
    let full_bytes = width / 8;
    let tail_bits = width % 8;
    let mut out = Vec::with_capacity(width * height);
    let mut buffer = [[0; 8]; 32];

    for row in data.chunks(row_bytes).take(height) {
        for chunk in row[..row.len().min(full_bytes)].chunks(buffer.len()) {
            for (expanded, &byte) in buffer.iter_mut().zip(chunk) {
                *expanded = (lut[byte as usize] ^ xor_mask).to_ne_bytes();
            }
            out.extend_from_slice(buffer[..chunk.len()].as_flattened());
        }

        if tail_bits != 0 && row.len() > full_bytes {
            let expanded = (lut[row[full_bytes] as usize] ^ xor_mask).to_ne_bytes();
            out.extend_from_slice(&expanded[..tail_bits]);
        }
    }
    out
}

fn original_mask_components(
    components: &[u16],
    num_components: usize,
    decode_arr: &[(f32, f32)],
    source_max: f32,
    invert: bool,
) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(components.len());

    for pixel in components.chunks(num_components) {
        for (component, (decode_min, decode_max)) in pixel.iter().zip(decode_arr) {
            let value = interpolate(*component as f32, 0.0, source_max, *decode_min, *decode_max);
            let value = if invert { 1.0 - value } else { value };
            decoded.push((value * 255.0 + 0.5) as u8);
        }
    }

    decoded
}

fn original_unpremultiply(image: &mut ImageData, alpha: &[u8], matte_rgb: &[u8]) {
    match image {
        ImageData::Rgb(rgb) => {
            for (pixel, &a) in rgb.data.as_chunks_mut::<3>().0.iter_mut().zip(alpha.iter()) {
                if a == 0 {
                    continue;
                }
                let inv_alpha = 255.0 / a as f32;
                for (c, &m) in pixel.iter_mut().zip(matte_rgb.iter()) {
                    let m = m as f32;
                    *c = (m + (*c as f32 - m) * inv_alpha) as u8;
                }
            }
        }
        ImageData::Luma(luma) => {
            let m = matte_rgb[0] as f32;
            for (c, &a) in luma.data.iter_mut().zip(alpha.iter()) {
                if a == 0 {
                    continue;
                }
                let inv_alpha = 255.0 / a as f32;
                *c = (m + (*c as f32 - m) * inv_alpha) as u8;
            }
        }
    }
}

// ---- parallel passes ------------------------------------------------------

/// Sizes below and above the parallel threshold, none a multiple of a chunk.
fn lengths() -> [usize; 5] {
    [0, 1, 4097, PARALLEL_MIN_BYTES + 12_347, 3 * PARALLEL_MIN_BYTES + 5]
}

#[test]
fn invert_matches_original() {
    for len in lengths() {
        let mut a = noise(len, 1);
        let mut b = a.clone();
        invert_samples(&mut a);
        original_invert(&mut b);
        assert!(a == b, "{len}");
    }
}

#[test]
fn eight_bit_samples_match_original() {
    let lut = noise(256 * 4, 7);
    for n in [1, 3, 4] {
        for len in lengths() {
            // Also lengths that end in a partial pixel.
            for len in [len, len + 1] {
                let data = noise(len, n as u32);
                assert!(
                    decode_8bit_samples(&data, n, &lut) == original_8bit(&data, n, &lut),
                    "n {n} len {len}"
                );
            }
        }
    }
}

#[test]
fn packed_samples_match_original() {
    for bpc in [1_u8, 2, 4] {
        let lut = noise(4 << bpc, bpc as u32);
        for n in [1, 3] {
            for (width, height) in [(1, 1), (7, 3), (13, 5), (1001, 601), (3001, 517)] {
                let row_bytes = (width as usize * n * bpc as usize).div_ceil(8);
                let full = noise(row_bytes * height as usize, width);
                // Complete data, truncated data (last rows missing) and extra data.
                for len in [full.len(), full.len() / 2 + 3, full.len() + 17] {
                    let data = noise(len, width);
                    let _ = &full;
                    assert!(
                        decode_packed_samples(&data, width, height, n, bpc, &lut)
                            == original_packed(&data, width, height, n, bpc, &lut),
                        "bpc {bpc} n {n} {width}x{height} len {len}"
                    );
                }
            }
        }
    }
}

#[test]
fn bilevel_matches_original() {
    for (width, height) in [(1_usize, 1_usize), (8, 2), (13, 7), (1003, 1201), (4096, 300), (8191, 257)] {
        let row_bytes = width.div_ceil(8);
        for len in [row_bytes * height, row_bytes * height / 2 + 1, row_bytes * height + 9] {
            let data = noise(len, width as u32);
            for invert in [false, true] {
                assert!(
                    bilevel_rows(&data, width, height, invert)
                        == original_bilevel(&data, width, height, invert),
                    "{width}x{height} len {len} invert {invert}"
                );
            }
        }
    }
}

#[test]
fn mask_components_match_original() {
    let to_u16 = |v: Vec<u8>| v.into_iter().map(|b| b as u16 * 3).collect::<Vec<_>>();
    for n in [1, 3] {
        for len in lengths() {
            let components = to_u16(noise(len + n - 1, 3));
            let full = [(0.0, 1.0), (1.0, 0.0), (0.2, 0.7)];
            for decode in [&full[..n], &full[..n.saturating_sub(1)]] {
                for invert in [false, true] {
                    assert!(
                        decode_mask_components(&components, n, decode, 765.0, invert)
                            == original_mask_components(&components, n, decode, 765.0, invert),
                        "n {n} len {len} decode {} invert {invert}",
                        decode.len()
                    );
                }
            }
        }
    }
}

#[test]
fn unpremultiply_matches_original() {
    for pixels in [0, 5, 1001, PARALLEL_MIN_BYTES / 3 + 77, PARALLEL_MIN_BYTES + 3] {
        // Alpha with zeros and full values; one alpha value short.
        let mut alpha = noise(pixels, 11);
        for a in alpha.iter_mut().step_by(7) {
            *a = 0;
        }
        for a in alpha.iter_mut().step_by(5) {
            *a = 255;
        }
        let alpha_short = &alpha[..pixels.saturating_sub(1)];
        let matte = [17_u8, 200, 99];
        for alpha in [&alpha[..], alpha_short] {
            let rgb = |data| {
                ImageData::Rgb(RgbData {
                    data,
                    width: 0,
                    height: 0,
                    interpolate: false,
                    scale_factors: (1.0, 1.0),
                })
            };
            let mut a = rgb(noise(pixels * 3, 5));
            let mut b = rgb(noise(pixels * 3, 5));
            unpremultiply(&mut a, alpha, &matte);
            original_unpremultiply(&mut b, alpha, &matte);
            let (ImageData::Rgb(a), ImageData::Rgb(b)) = (a, b) else { unreachable!() };
            assert!(a.data == b.data, "rgb {pixels}");

            let luma = |data| {
                ImageData::Luma(LumaData {
                    data,
                    width: 0,
                    height: 0,
                    interpolate: false,
                    scale_factors: (1.0, 1.0),
                })
            };
            let mut a = luma(noise(pixels, 9));
            let mut b = luma(noise(pixels, 9));
            unpremultiply(&mut a, alpha, &matte);
            original_unpremultiply(&mut b, alpha, &matte);
            let (ImageData::Luma(a), ImageData::Luma(b)) = (a, b) else { unreachable!() };
            assert!(a.data == b.data, "luma {pixels}");
        }
    }
}

// ---- the composition pdfrust-scene does -----------------------------------

/// The decoded image: premultiplied RGBA8, size, scale, interpolation.
type Composed = (Vec<u8>, u32, u32, (f64, f64), bool);

/// `with_rgba` + `to_image` + `compose_rgba` (pdfrust-scene record.rs).
fn reference(r: &RasterImage<'_>) -> Option<Composed> {
    let mut out = None;
    r.with_rgba(|data, alpha| out = to_image(data, alpha), None);
    out
}

fn to_image(data: ImageData, alpha: Option<LumaData>) -> Option<Composed> {
    let (sx, sy) = data.scale_factors();
    let interpolate = data.interpolate() || alpha.as_ref().is_some_and(|a| a.interpolate);
    let (w, h) = (data.width(), data.height());
    if w == 0 || h == 0 {
        return None;
    }
    let (tw, th) = match &alpha {
        Some(a) => (w.max(a.width), h.max(a.height)),
        None => (w, h),
    };
    let (src, n): (&[u8], usize) = match &data {
        ImageData::Rgb(rgb) => (&rgb.data, 3),
        ImageData::Luma(l) => (&l.data, 1),
    };
    if src.len() < w as usize * h as usize * n {
        return None;
    }
    let alpha_src = match &alpha {
        Some(a)
            if a.width > 0 && a.height > 0 && a.data.len() >= a.width as usize * a.height as usize =>
        {
            Some((&a.data[..], a.width as usize, a.height as usize))
        }
        Some(_) => return None,
        None => None,
    };
    let rgba = compose_rgba(src, w as usize, h as usize, n, alpha_src, tw as usize, th as usize);
    let scale = (sx as f64 * w as f64 / tw as f64, sy as f64 * h as f64 / th as f64);
    Some((rgba, tw, th, scale, interpolate))
}

fn compose_rgba(
    src: &[u8],
    sw: usize,
    sh: usize,
    n: usize,
    alpha: Option<(&[u8], usize, usize)>,
    dw: usize,
    dh: usize,
) -> Vec<u8> {
    let mut out = vec![0_u8; dw * dh * 4];
    let same = dw == sw && dh == sh;
    let xmap: Vec<usize> = if same {
        Vec::new()
    } else {
        (0..dw).map(|x| (x * sw / dw).min(sw - 1)).collect()
    };
    let amap: Vec<usize> = match alpha {
        Some((_, aw, ah)) if aw != dw || ah != dh => {
            (0..dw).map(|x| (x * aw / dw).min(aw - 1)).collect()
        }
        _ => Vec::new(),
    };
    for (y, row) in out.chunks_mut(dw * 4).enumerate() {
        let sy = if same { y } else { (y * sh / dh).min(sh - 1) };
        let srow = &src[sy * sw * n..(sy + 1) * sw * n];
        let px = row.as_chunks_mut::<4>().0;
        match (n, same) {
            (3, true) => {
                for (d, s) in px.iter_mut().zip(srow.as_chunks::<3>().0) {
                    *d = [s[0], s[1], s[2], 255];
                }
            }
            (3, false) => {
                for (d, &sx) in px.iter_mut().zip(&xmap) {
                    *d = [srow[sx * 3], srow[sx * 3 + 1], srow[sx * 3 + 2], 255];
                }
            }
            (_, true) => {
                for (d, &g) in px.iter_mut().zip(srow) {
                    *d = [g, g, g, 255];
                }
            }
            (_, false) => {
                for (d, &sx) in px.iter_mut().zip(&xmap) {
                    let g = srow[sx];
                    *d = [g, g, g, 255];
                }
            }
        }
        if let Some((a, aw, ah)) = alpha {
            let ay = (y * ah / dh).min(ah - 1);
            let arow = &a[ay * aw..(ay + 1) * aw];
            for (x, d) in px.iter_mut().enumerate() {
                let al = if amap.is_empty() { arow[x] } else { arow[amap[x]] } as u32;
                if al != 255 {
                    d[0] = ((d[0] as u32 * al + 127) / 255) as u8;
                    d[1] = ((d[1] as u32 * al + 127) / 255) as u8;
                    d[2] = ((d[2] as u32 * al + 127) / 255) as u8;
                    d[3] = al as u8;
                }
            }
        }
    }
    out
}

/// The fused path, into a buffer that is not zeroed (so every byte has to
/// be written).
fn fused(r: &RasterImage<'_>) -> Option<Composed> {
    let mut buf = Vec::new();
    let info = r.decode_rgba8_premultiplied(None, |info| {
        buf = vec![0xA5; info.byte_len()];
        Some((&mut buf[..], false))
    })?;
    Some((buf, info.width, info.height, info.scale(), info.interpolate))
}

// ---- test documents -------------------------------------------------------

/// A one-page PDF drawing each image once (`/Im0`, `/Im1`, ...), each after
/// its graphics state (`/GS0`, ...). Objects are given as complete bodies.
struct TestPdf {
    objects: Vec<Vec<u8>>,
}

impl TestPdf {
    fn new() -> Self {
        // 1: catalog, 2: pages, 3: page, 4: content; filled in by `finish`.
        Self { objects: vec![Vec::new(); 4] }
    }

    fn add(&mut self, body: Vec<u8>) -> usize {
        self.objects.push(body);
        self.objects.len()
    }

    fn stream(&mut self, dict: &str, data: &[u8]) -> usize {
        let mut body = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        self.add(body)
    }

    /// `images`: (image object, graphics state dictionary or "").
    fn finish(mut self, images: &[(usize, &str)]) -> Vec<u8> {
        let mut content = String::new();
        let mut xobjects = String::new();
        let mut states = String::new();
        for (i, (id, gs)) in images.iter().enumerate() {
            xobjects.push_str(&format!("/Im{i} {id} 0 R "));
            states.push_str(&format!("/GS{i} << {gs} >> "));
            content.push_str(&format!("q /GS{i} gs 50 0 0 50 {} 0 cm /Im{i} Do Q\n", i * 60));
        }
        self.objects[0] = b"<< /Type /Catalog /Pages 2 0 R >>".to_vec();
        self.objects[1] = b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec();
        self.objects[2] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 2000 100] /Resources << /XObject << {xobjects}>> /ExtGState << {states}>> >> /Contents 4 0 R >>"
        )
        .into_bytes();
        let mut c = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        c.extend_from_slice(content.as_bytes());
        c.extend_from_slice(b"\nendstream");
        self.objects[3] = c;

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in self.objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", self.objects.len() + 1).as_bytes(),
        );
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                self.objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}

/// Runs both paths on every raster image, captures a deferred handle and
/// keeps the reference result to compare the handle against later.
struct Compare {
    checked: usize,
    fused_declined: usize,
    deferred: Vec<(DeferredImage, Option<Composed>)>,
}

impl<'a> Device<'a> for Compare {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_image(&mut self, image: Image<'a, '_>, _: ImageDrawProps<'a>) {
        let Image::Raster(r) = image else { return };
        let expected = reference(&r);
        let got = fused(&r);
        match &got {
            Some(_) => assert!(got == expected, "image {}x{}", r.width(), r.height()),
            // Declining is allowed (the caller falls back), wrong pixels are not.
            None => self.fused_declined += 1,
        }
        let handle = r.deferred().expect("an image XObject has an object id");
        assert_eq!(handle.cache_key(), r.cache_key());
        self.deferred.push((handle, expected));
        self.checked += 1;
    }
}

fn check(pdf: Vec<u8>, images: usize) -> Compare {
    let pdf = Pdf::new(Arc::new(pdf)).unwrap();
    let page = &pdf.pages()[0];
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(
        Affine::IDENTITY,
        Rect::new(0.0, 0.0, 2000.0, 100.0),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut device = Compare { checked: 0, fused_declined: 0, deferred: Vec::new() };
    interpret_page(page, &mut ctx, &mut device);
    assert_eq!(device.checked, images);

    // The handles decode on other threads, after interpretation, to the same
    // bytes through both paths.
    let xref = pdf.xref();
    std::thread::scope(|s| {
        for (handle, expected) in &device.deferred {
            s.spawn(move || {
                let image = handle.resolve(xref).expect("resolve");
                assert!(reference(&image) == *expected);
                if let Some(got) = fused(&image) {
                    assert!(Some(got) == *expected);
                }
            });
        }
    });
    device
}

/// Raw (unfiltered) image samples of `w x h` with `n` components.
fn samples(w: usize, h: usize, n: usize, seed: u32) -> Vec<u8> {
    noise(w * h * n, seed)
}

/// An alpha plane with fully transparent, fully opaque and partial pixels.
fn alpha_plane(w: usize, h: usize, seed: u32) -> Vec<u8> {
    let mut a = noise(w * h, seed);
    for (i, v) in a.iter_mut().enumerate() {
        match i % 5 {
            0 => *v = 0,
            1 => *v = 255,
            _ => {}
        }
    }
    a
}

fn mask(pdf: &mut TestPdf, w: usize, h: usize, extra: &str) -> usize {
    pdf.stream(
        &format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 {extra}"),
        &alpha_plane(w, h, (w * 31 + h) as u32),
    )
}

fn image(pdf: &mut TestPdf, w: usize, h: usize, cs: &str, n: usize, extra: &str) -> usize {
    pdf.stream(
        &format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace {cs} /BitsPerComponent 8 {extra}"),
        &samples(w, h, n, (w + h * 7) as u32),
    )
}

const INVERT_TR: &str = "/TR << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>";
const GAMMA_TR: &str = "/TR << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 2.2 >>";

#[test]
fn fused_matches_reference_small_images() {
    let mut pdf = TestPdf::new();
    let mut list = Vec::new();

    // RGB and gray, no mask, odd sizes.
    list.push((image(&mut pdf, 37, 23, "/DeviceRGB", 3, ""), ""));
    list.push((image(&mut pdf, 41, 17, "/DeviceGray", 1, ""), ""));
    // Soft masks of the same size, larger and smaller than the image.
    let m = mask(&mut pdf, 41, 17, "");
    list.push((image(&mut pdf, 41, 17, "/DeviceGray", 1, &format!("/SMask {m} 0 R")), ""));
    let m = mask(&mut pdf, 61, 45, "/Interpolate true");
    list.push((image(&mut pdf, 30, 20, "/DeviceRGB", 3, &format!("/SMask {m} 0 R")), ""));
    let m = mask(&mut pdf, 30, 20, "");
    list.push((image(&mut pdf, 61, 45, "/DeviceRGB", 3, &format!("/SMask {m} 0 R")), ""));
    // Wider but shorter mask.
    let m = mask(&mut pdf, 70, 9, "");
    list.push((image(&mut pdf, 33, 19, "/DeviceRGB", 3, &format!("/SMask {m} 0 R /Interpolate true")), ""));
    // CMYK (not a JPEG), inverted decode array, soft mask.
    let m = mask(&mut pdf, 33, 19, "");
    list.push((
        image(&mut pdf, 33, 19, "/DeviceCMYK", 4, &format!("/SMask {m} 0 R /Decode [1 0 1 0 1 0 1 0]")),
        "",
    ));
    // Matte (un-premultiplied colour), RGB and gray; and a matte whose mask
    // has a different size (then ignored).
    let m = mask(&mut pdf, 29, 31, "/Matte [0.2 0.5 0.9]");
    list.push((image(&mut pdf, 29, 31, "/DeviceRGB", 3, &format!("/SMask {m} 0 R")), ""));
    let m = mask(&mut pdf, 29, 31, "/Matte [0.7]");
    list.push((image(&mut pdf, 29, 31, "/DeviceGray", 1, &format!("/SMask {m} 0 R")), ""));
    let m = mask(&mut pdf, 15, 31, "/Matte [0.2 0.5 0.9]");
    list.push((image(&mut pdf, 29, 31, "/DeviceRGB", 3, &format!("/SMask {m} 0 R")), ""));
    // A `/Mask` image instead of `/SMask`, and a colour key mask.
    let m = mask(&mut pdf, 19, 11, "");
    list.push((image(&mut pdf, 19, 11, "/DeviceRGB", 3, &format!("/Mask {m} 0 R")), ""));
    list.push((image(&mut pdf, 19, 11, "/DeviceRGB", 3, "/Mask [0 120 10 200 0 255]"), ""));
    // Transfer functions on RGB, gray and CMYK.
    list.push((image(&mut pdf, 23, 13, "/DeviceRGB", 3, ""), INVERT_TR));
    list.push((image(&mut pdf, 23, 13, "/DeviceGray", 1, ""), GAMMA_TR));
    let m = mask(&mut pdf, 23, 13, "/Matte [0.1 0.2 0.3 0.4]");
    list.push((image(&mut pdf, 23, 13, "/DeviceCMYK", 4, &format!("/SMask {m} 0 R")), GAMMA_TR));
    // Indexed (4-bit), 1-bit gray with inverted decode, 2-bit RGB.
    let lookup = "<000000FF000000FF000000FFFFFF00FF00FF00FFFF808080123456654321ABCDEF>";
    let id = pdf.stream(
        &format!("/Type /XObject /Subtype /Image /Width 29 /Height 13 /ColorSpace [/Indexed /DeviceRGB 10 {lookup}] /BitsPerComponent 4"),
        &noise(15 * 13, 3),
    );
    list.push((id, ""));
    let id = pdf.stream(
        "/Type /XObject /Subtype /Image /Width 77 /Height 5 /ColorSpace /DeviceGray /BitsPerComponent 1 /Decode [1 0]",
        &noise(10 * 5, 4),
    );
    list.push((id, ""));
    let id = pdf.stream(
        "/Type /XObject /Subtype /Image /Width 21 /Height 9 /ColorSpace /DeviceRGB /BitsPerComponent 2",
        &noise(16 * 9, 5),
    );
    list.push((id, ""));
    // Too little data: the image gets shorter.
    let id = pdf.stream(
        "/Type /XObject /Subtype /Image /Width 40 /Height 30 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        &noise(40 * 3 * 17 + 5, 6),
    );
    list.push((id, ""));

    let n = list.len();
    let device = check(pdf.finish(&list), n);
    // Only the documented unsupported case may decline; none occurs here.
    assert_eq!(device.fused_declined, 0);
}

#[test]
fn fused_matches_reference_large_images() {
    // Above the thresholds of the parallel passes and of the mask prefetch,
    // with sizes that are no multiple of a strip.
    let mut pdf = TestPdf::new();
    let mut list = Vec::new();
    let m = mask(&mut pdf, 1101, 1003, "");
    list.push((image(&mut pdf, 1101, 1003, "/DeviceRGB", 3, &format!("/SMask {m} 0 R")), ""));
    let m = mask(&mut pdf, 1201, 901, "/Matte [0.3 0.6 0.1 0.2]");
    list.push((
        image(&mut pdf, 1201, 901, "/DeviceCMYK", 4, &format!("/SMask {m} 0 R /Decode [1 0 1 0 1 0 1 0]")),
        "",
    ));
    let m = mask(&mut pdf, 517, 1301, "");
    list.push((image(&mut pdf, 1031, 1037, "/DeviceGray", 1, &format!("/SMask {m} 0 R")), GAMMA_TR));
    let id = pdf.stream(
        "/Type /XObject /Subtype /Image /Width 3001 /Height 1201 /ColorSpace /DeviceGray /BitsPerComponent 1",
        &noise(376 * 1201, 8),
    );
    list.push((id, ""));
    let n = list.len();
    let device = check(pdf.finish(&list), n);
    assert_eq!(device.fused_declined, 0);
}

/// A handle resolved against another document is rejected.
#[test]
fn deferred_rejects_other_documents() {
    let mut a = TestPdf::new();
    let id = image(&mut a, 7, 5, "/DeviceRGB", 3, "");
    let a = a.finish(&[(id, "")]);
    let mut b = TestPdf::new();
    let id = image(&mut b, 9, 5, "/DeviceRGB", 3, "");
    let b = b.finish(&[(id, "")]);

    let device = check(a, 1);
    let other = Pdf::new(Arc::new(b)).unwrap();
    assert!(device.deferred[0].0.resolve(other.xref()).is_none());
}
