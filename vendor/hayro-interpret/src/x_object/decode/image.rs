use super::mask::decode_mask;
use super::{
    DecodeContext, PARALLEL_MIN_BYTES, decode_context, decode_u8_samples, fix_image_length,
    invert_samples, unpack_samples,
};
use crate::color::{ColorComponents, ColorSpace, ToLuma, ToRgb};
use crate::interpret::state::ActiveTransferFunction;
use crate::x_object::image::ImageXObject;
use crate::{ImageData, LumaData, RenderingIntent, RgbData, RgbaInfo};
use hayro_syntax::object::Stream;
use hayro_syntax::object::dict::keys::*;
use rayon::prelude::*;
use smallvec::SmallVec;

// pdfrust: raw image samples for print-production tools.
mod pdfrust_components;

pub(crate) struct DecodedImage {
    pub(crate) image: ImageData,
    pub(crate) alpha: Option<LumaData>,
}

pub(crate) fn decode_image(
    obj: &ImageXObject<'_>,
    target_dimension: Option<(u32, u32)>,
) -> Option<DecodedImage> {
    ImageDecoder::new(obj, target_dimension)?.decode()
}

/// pdfrust: decode straight into premultiplied RGBA8 (see
/// [`crate::RasterImage::decode_rgba8_premultiplied`]).
pub(crate) fn decode_image_rgba8<'b>(
    obj: &ImageXObject<'_>,
    target_dimension: Option<(u32, u32)>,
    alloc: impl FnOnce(&RgbaInfo) -> Option<(&'b mut [u8], bool)>,
) -> Option<RgbaInfo> {
    match decode_jpeg_in_place(obj, target_dimension, alloc) {
        InPlace::Done(result) => result,
        InPlace::NotApplicable(alloc) => {
            ImageDecoder::new(obj, target_dimension)?.decode_rgba8(alloc)
        }
    }
}

enum InPlace<A> {
    Done(Option<RgbaInfo>),
    NotApplicable(A),
}

/// Whether the decode array maps the 8-bit samples to themselves
/// (`Some(false)`), to `255 - v` (`Some(true)`) or neither (`None`).
fn direct_invert(
    color_space: &ColorSpace,
    bits_per_component: u8,
    decode_arr: &[(f32, f32)],
) -> Option<bool> {
    let component_ranges = color_space.component_ranges();
    let default_decode = color_space.default_decode_arr(bits_per_component as f32);
    let inverted_default_decode = color_space.inverted_default_decode_arr(bits_per_component as f32);
    let inverted_component_ranges = component_ranges
        .iter()
        .map(|(min, max)| (*max, *min))
        .collect::<SmallVec<[(f32, f32); 4]>>();
    let is_indexed = color_space.is_indexed();

    if bits_per_component == 8
        && (decode_arr == component_ranges.as_slice()
            || is_indexed && decode_arr == default_decode.as_slice())
    {
        Some(false)
    } else if bits_per_component == 8
        && (decode_arr == inverted_component_ranges.as_slice()
            || is_indexed && decode_arr == inverted_default_decode.as_slice())
    {
        Some(true)
    } else {
        None
    }
}

/// Filters that do not carry image metadata: a mask decoded through them
/// has the width of its dictionary and at most its height (see
/// `decode_context` and `fix_image_length`).
fn plain_filters(stream: &Stream<'_>) -> bool {
    use hayro_syntax::Filter;

    stream.filters().iter().all(|f| {
        matches!(
            f,
            Filter::AsciiHexDecode
                | Filter::Ascii85Decode
                | Filter::LzwDecode
                | Filter::FlateDecode
                | Filter::RunLengthDecode
                | Filter::Crypt
        )
    })
}

/// pdfrust: a CMYK/YCCK JPEG (the usual print image) whose alpha plane is not
/// larger than the image is decoded by zune-jpeg straight into the caller's
/// buffer (4 bytes per pixel, like the RGBA output), then converted to RGBA in
/// place, strip by strip. Peak memory is then the output plus the soft mask.
/// Every other image takes the generic fused path (`NotApplicable`).
///
/// The steps are those of `decode_context`, `decode_planes` (direct
/// samples, optional inversion), `convert_to_rgb`, the transfer function,
/// `decode_alpha` (soft mask, matte) and the composition, so the bytes are
/// the same; the tests compare both paths.
fn decode_jpeg_in_place<'b, A>(
    obj: &ImageXObject<'_>,
    target_dimension: Option<(u32, u32)>,
    alloc: A,
) -> InPlace<A>
where
    A: FnOnce(&RgbaInfo) -> Option<(&'b mut [u8], bool)>,
{
    use hayro_syntax::Filter;
    use hayro_syntax::object::Array;
    use hayro_syntax::object::stream::{ImageColorSpace, ImageDecodeParams};

    let dict = obj.stream.dict();
    let filters = obj.stream.filters();
    let skip = usize::from(filters.first() == Some(&Filter::Crypt));
    let is_jpeg = filters.len() == skip + 1 && filters[skip] == Filter::DctDecode;
    let has_color_key = dict.get::<SmallVec<[u16; 4]>>(MASK).is_some();
    if !is_jpeg
        || has_color_key
        || dict.get::<u8>(SMASK_IN_DATA) == Some(1)
        || obj.color_space.as_ref().is_some_and(|cs| cs.num_components() != 4)
    {
        return InPlace::NotApplicable(alloc);
    }

    // The soft mask, decoded at the same time as the JPEG when its size is
    // known not to exceed the image, else first.
    let mask = mask_stream(obj);
    let mask_dims = mask.as_ref().and_then(|m| {
        let d = m.dict();
        let w = d.get::<u32>(W).or_else(|| d.get::<u32>(WIDTH))?;
        let h = d.get::<u32>(H).or_else(|| d.get::<u32>(HEIGHT))?;
        Some((w, h))
    });
    let mask_interpolate = mask.as_ref().is_some_and(|m| {
        let d = m.dict();
        d.get::<bool>(I)
            .or_else(|| d.get::<bool>(INTERPOLATE))
            .unwrap_or(false)
    });
    let mask_is_plain = mask.as_ref().is_some_and(plain_filters);

    // cf. `decode_context`.
    let dict_bpc = dict
        .get::<u8>(BPC)
        .or_else(|| dict.get::<u8>(BITS_PER_COMPONENT));
    let decode_params = ImageDecodeParams {
        is_indexed: false,
        bpc: dict_bpc,
        num_components: obj.color_space.as_ref().map(|c| c.num_components()),
        target_dimension,
        width: obj.width(),
        height: obj.height(),
    };

    // Everything that only depends on the JPEG header, checked before the
    // buffer is allocated.
    let plan_for = |header: &hayro_syntax::object::stream::DctHeader| -> Option<Plan> {
        let color_space = obj
            .color_space
            .clone()
            .or_else(|| match header.color_space {
                Some(ImageColorSpace::Gray) => Some(ColorSpace::device_gray()),
                Some(ImageColorSpace::Rgb) => Some(ColorSpace::device_rgb()),
                Some(ImageColorSpace::Cmyk) => Some(ColorSpace::device_cmyk()),
                Some(ImageColorSpace::Unknown(_)) | None => None,
            })
            .unwrap_or(ColorSpace::device_gray());
        let n = color_space.num_components() as usize;
        // 8 bits per sample, one byte per component, exactly `w * h` pixels
        // (so `fix_image_length` changes nothing).
        if n != 4 || header.components != 4 || header.width == 0 || header.height == 0 {
            return None;
        }
        // An in-place conversion would leave a non-RGB buffer (the generic
        // path rejects that case).
        if color_space.convert_in_place(&mut []).is_some() {
            return None;
        }
        let decode_arr = dict
            .get::<Array<'_>>(D)
            .or_else(|| dict.get::<Array<'_>>(DECODE))
            .map(|a| a.iter::<(f32, f32)>().collect::<SmallVec<[(f32, f32); 4]>>())
            .unwrap_or(color_space.default_decode_arr(8.0));
        let invert = direct_invert(&color_space, 8, &decode_arr)?;
        Some(Plan {
            color_space,
            invert,
            ycck: header.ycck,
            scale_factors: (
                obj.width() as f32 / header.width as f32,
                obj.height() as f32 / header.height as f32,
            ),
            w: header.width,
            h: header.height,
        })
    };

    // A mask through plain filters has the width of its dictionary and at
    // most its height, so if those fit the image it can be decoded while the
    // JPEG is; otherwise it is decoded first and its real size checked.
    let concurrent_mask = mask_is_plain && mask_dims.is_some();
    let alpha_first = (mask.is_some() && !concurrent_mask)
        .then(|| decode_mask_stream(obj, target_dimension));
    // The alpha plane size, or what bounds it.
    let (aw, ah, has_alpha, alpha_interpolate) = match &alpha_first {
        Some(Some(a)) => (a.width, a.height, true, a.interpolate),
        Some(None) => (0, 0, false, false),
        None => match mask_dims {
            Some((w, h)) => (w, h, true, mask_interpolate),
            None => (0, 0, false, false),
        },
    };

    let mut alloc = Some(alloc);
    let mut plan: Option<(Plan, RgbaInfo)> = None;
    let mut out_slot: Option<&'b mut [u8]> = None;
    let mut decode_jpeg = || {
        let slot = &mut out_slot;
        // YCCK samples are converted to CMYK per strip, in `FusedJob::run`.
        obj.stream.decode_dct_into(&decode_params, true, |header| {
            let p = plan_for(header)?;
            if aw > p.w || ah > p.h {
                return None;
            }
            let info = RgbaInfo {
                width: p.w,
                height: p.h,
                color_width: p.w,
                color_height: p.h,
                scale_factors: p.scale_factors,
                interpolate: obj.interpolate || has_alpha && alpha_interpolate,
            };
            plan = Some((p, info));
            let (out, zeroed) = (alloc.take().unwrap())(&info)?;
            if out.len() != info.byte_len() {
                return None;
            }
            *slot = Some(out);
            slot.as_deref_mut().map(|out| (out, zeroed))
        })
    };

    let (decoded, alpha) = if concurrent_mask {
        let mut alpha = None;
        let decoded = rayon::in_place_scope(|s| {
            s.spawn(|_| alpha = decode_mask_stream(obj, target_dimension));
            decode_jpeg()
        });
        (decoded, alpha)
    } else {
        (decode_jpeg(), alpha_first.flatten())
    };

    match (alloc, plan, out_slot) {
        // Not a JPEG this path handles (not CMYK, unusual decode array, alpha
        // plane larger than the image), or its header could not be read:
        // `alloc` was not called, the generic path takes over.
        (Some(alloc), _, _) => InPlace::NotApplicable(alloc),
        (None, Some((plan, info)), Some(out)) if decoded.is_some() => {
            InPlace::Done(finish_in_place(obj, plan, info, alpha, out))
        }
        // The caller gave up, or the JPEG data could not be decoded (so the
        // generic path fails too).
        (None, _, out) => {
            if out.is_some() && decoded.is_none() {
                (obj.warning_sink)(crate::InterpreterWarning::ImageDecodeFailure);
            }
            InPlace::Done(None)
        }
    }
}

/// pdfrust: a preview of a JPEG image at 1/8 of its size (see
/// [`crate::RasterImage::decode_rgba8_preview`]): the DC image of the JPEG
/// (`Stream::decode_dct_dc_into`, one sample per 8x8 block) through the same
/// colour path as the full decode (YCCK, `/Decode` inversion, colour space,
/// transfer function, matte, premultiplication), with the soft mask reduced
/// to the same size by averaging.
pub(crate) fn decode_image_rgba8_preview<'b>(
    obj: &ImageXObject<'_>,
    alloc: impl FnOnce(&RgbaInfo) -> Option<(&'b mut [u8], bool)> + Send,
) -> Option<RgbaInfo> {
    use hayro_syntax::Filter;
    use hayro_syntax::object::Array;
    use hayro_syntax::object::stream::{ImageColorSpace, ImageDecodeParams};

    let dict = obj.stream.dict();
    let filters = obj.stream.filters();
    let skip = usize::from(filters.first() == Some(&Filter::Crypt));
    if filters.len() != skip + 1
        || filters[skip] != Filter::DctDecode
        || dict.get::<SmallVec<[u16; 4]>>(MASK).is_some()
        || dict.get::<u8>(SMASK_IN_DATA) == Some(1)
    {
        return None;
    }
    let (pw, ph) = (obj.width().div_ceil(8), obj.height().div_ceil(8));
    let decode_params = ImageDecodeParams {
        is_indexed: false,
        bpc: dict
            .get::<u8>(BPC)
            .or_else(|| dict.get::<u8>(BITS_PER_COMPONENT)),
        num_components: obj.color_space.as_ref().map(|c| c.num_components()),
        target_dimension: None,
        width: obj.width(),
        height: obj.height(),
    };

    // The DC image (into the caller's buffer when it has 4 samples per
    // pixel, like the RGBA output) and the reduced soft mask, at once.
    let mut alloc = Some(alloc);
    let mut out_slot: Option<&'b mut [u8]> = None;
    let mut samples: Vec<u8> = Vec::new();
    let mut header_cs = None;
    let (header, alpha) = rayon::join(
        || {
            let out_slot = &mut out_slot;
            let samples = &mut samples;
            let alloc = &mut alloc;
            let header_cs = &mut header_cs;
            obj.stream.decode_dct_dc_into(&decode_params, true, |h| {
                if (h.width, h.height) != (pw, ph) || h.components == 0 {
                    return None;
                }
                *header_cs = Some(h.color_space);
                if h.components == 4 {
                    let info = preview_info(obj, pw, ph);
                    let (out, _) = (alloc.take().unwrap())(&info)?;
                    if out.len() != h.byte_len() {
                        return None;
                    }
                    *out_slot = Some(out);
                    out_slot.as_deref_mut().map(|o| (o, false))
                } else {
                    *samples = vec![0; h.byte_len()];
                    Some((&mut samples[..], false))
                }
            })
        },
        || preview_alpha(obj, pw as usize, ph as usize),
    );
    let header = header?;
    let alpha = alpha?;

    let color_space = obj
        .color_space
        .clone()
        .or_else(|| match header_cs.flatten() {
            Some(ImageColorSpace::Gray) => Some(ColorSpace::device_gray()),
            Some(ImageColorSpace::Rgb) => Some(ColorSpace::device_rgb()),
            Some(ImageColorSpace::Cmyk) => Some(ColorSpace::device_cmyk()),
            Some(ImageColorSpace::Unknown(_)) | None => None,
        })
        .unwrap_or(ColorSpace::device_gray());
    let n = color_space.num_components() as usize;
    if n != header.components || n == 0 {
        return None;
    }
    if n != 3 && color_space.convert_in_place(&mut []).is_some() {
        return None;
    }
    let decode_arr = dict
        .get::<Array<'_>>(D)
        .or_else(|| dict.get::<Array<'_>>(DECODE))
        .map(|a| a.iter::<(f32, f32)>().collect::<SmallVec<[(f32, f32); 4]>>())
        .unwrap_or(color_space.default_decode_arr(8.0));
    let invert = direct_invert(&color_space, 8, &decode_arr)?;
    let (cw, ch) = (pw as usize, ph as usize);
    let matte = matte_rgb(obj, &color_space).filter(|_| alpha.is_some());
    let alpha_plane = alpha.as_ref().map(|a| (&a[..], cw, ch));
    let info = preview_info(obj, pw, ph);

    let job = |src, kind| FusedJob {
        src,
        kind,
        sw: cw,
        sh: ch,
        color_space: &color_space,
        rendering_intent: obj.rendering_intent,
        transfer_function: obj.transfer_function.as_ref(),
        matte,
        alpha: alpha_plane,
        dw: cw,
        dh: ch,
    };
    if n == 4 {
        let out = out_slot?;
        let prepare = Prepare { ycck: header.ycck, invert };
        return job(Source::InPlace(prepare), SourceKind::Color { n: 4 }).run(out).then_some(info);
    }
    // cf. `decode_planes`.
    if invert {
        invert_samples(&mut samples);
    }
    let kind = if obj
        .transfer_function
        .as_ref()
        .is_none_or(|t| matches!(t, ActiveTransferFunction::Single(_)))
        && color_space.to_luma(&mut samples).is_some()
    {
        if let Some(tf) = &obj.transfer_function {
            tf.apply_to(&mut samples);
        }
        SourceKind::Luma
    } else {
        SourceKind::Color { n }
    };
    let (out, _) = (alloc.take()?)(&info)?;
    if out.len() != cw * ch * 4 {
        return None;
    }
    job(Source::Slice(&samples), kind).run(out).then_some(info)
}

/// The [`RgbaInfo`] of a `pw x ph` preview of `obj`: it covers the image's
/// unit square like the full decode does.
fn preview_info(obj: &ImageXObject<'_>, pw: u32, ph: u32) -> RgbaInfo {
    RgbaInfo {
        width: pw,
        height: ph,
        color_width: pw,
        color_height: ph,
        scale_factors: (obj.width() as f32 / pw as f32, obj.height() as f32 / ph as f32),
        // Drawn magnified 8 times: smooth it.
        interpolate: true,
    }
}

/// The soft mask of `obj` reduced to `pw x ph` by averaging (`Some(None)`
/// without one); `None` if the preview cannot be made consistently (a mask
/// that fails to decode, or decodes to fewer samples than its size).
///
/// An 8-bit `/FlateDecode` mask without a predictor, at least as large as
/// the preview (the usual print soft mask), is inflated piecewise and
/// averaged on the fly: no full-size buffer, and a fraction of the time of
/// the full decode (which grows a buffer of the full size). Others are
/// decoded as for the full image and then averaged.
fn preview_alpha(obj: &ImageXObject<'_>, pw: usize, ph: usize) -> Option<Option<Vec<u8>>> {
    let Some(mask) = mask_stream(obj) else { return Some(None) };
    let md = mask.dict();
    let aw = md.get::<u32>(W).or_else(|| md.get::<u32>(WIDTH))? as usize;
    let ah = md.get::<u32>(H).or_else(|| md.get::<u32>(HEIGHT))? as usize;
    let bpc = md.get::<u8>(BPC).or_else(|| md.get::<u8>(BITS_PER_COMPONENT));
    let decode = md
        .get::<SmallVec<[f32; 2]>>(D)
        .or_else(|| md.get::<SmallVec<[f32; 2]>>(DECODE));
    let invert = match decode.as_deref() {
        None => Some(false),
        Some([a, b]) if *a == 0.0 && *b == 1.0 => Some(false),
        Some([a, b]) if *a == 1.0 && *b == 0.0 => Some(true),
        _ => None,
    };
    let is_mask_image = md.get::<bool>(IM).or_else(|| md.get::<bool>(IMAGE_MASK)).unwrap_or(false);
    if bpc == Some(8) && !is_mask_image && aw >= pw && ah >= ph && aw > 0 && ah > 0 {
        if let Some(invert) = invert {
            let mut acc = BoxAverage::new(aw, ah, pw, ph);
            let total = mask.decode_flate_chunks(|chunk| acc.add(chunk));
            if let Some(total) = total {
                if total < aw * ah {
                    return None;
                }
                let mut a = acc.finish()?;
                if invert {
                    for v in &mut a {
                        *v = 255 - *v;
                    }
                }
                return Some(Some(a));
            }
        }
    }
    // Any other mask: decoded as for the full image.
    let luma = decode_mask_stream(obj, None)?;
    let (aw, ah) = (luma.width as usize, luma.height as usize);
    if aw == 0 || ah == 0 || luma.data.len() < aw * ah {
        return None;
    }
    Some(Some(box_average_any(&luma.data, aw, ah, pw, ph)))
}

/// Averages a `aw x ah` plane, given as consecutive pieces of its rows,
/// into a `pw x ph` plane (`aw >= pw`, `ah >= ph`): output pixel `(x, y)` is
/// the mean of source columns `x * aw / pw .. (x + 1) * aw / pw` and rows
/// likewise, rounded. The rows of an output row are summed per column first
/// (a loop that vectorizes), the columns of a cell once per output row.
struct BoxAverage {
    aw: usize,
    ah: usize,
    pw: usize,
    ph: usize,
    /// Source column range of each output column.
    cols: Vec<(usize, usize)>,
    /// Column sums of the current output row's source rows.
    sums: Vec<u32>,
    /// Source row and column of the next sample.
    y: usize,
    x: usize,
    out: Vec<u8>,
}

impl BoxAverage {
    fn new(aw: usize, ah: usize, pw: usize, ph: usize) -> Self {
        let cols = (0..pw).map(|x| (x * aw / pw, (x + 1) * aw / pw)).collect();
        Self { aw, ah, pw, ph, cols, sums: vec![0; aw], y: 0, x: 0, out: Vec::with_capacity(pw * ph) }
    }

    /// Add the next samples; `false` once all rows were given.
    fn add(&mut self, mut chunk: &[u8]) -> bool {
        while !chunk.is_empty() {
            if self.y >= self.ah {
                return false;
            }
            let take = (self.aw - self.x).min(chunk.len());
            for (s, &v) in self.sums[self.x..self.x + take].iter_mut().zip(&chunk[..take]) {
                *s += v as u32;
            }
            chunk = &chunk[take..];
            self.x += take;
            if self.x == self.aw {
                self.x = 0;
                self.row_done();
            }
        }
        true
    }

    fn row_done(&mut self) {
        self.y += 1;
        let py = self.out.len() / self.pw;
        let (r0, r1) = (py * self.ah / self.ph, (py + 1) * self.ah / self.ph);
        if self.y == r1 {
            let rows = (r1 - r0) as u32;
            for &(x0, x1) in &self.cols {
                let s: u32 = self.sums[x0..x1].iter().sum();
                let n = rows * (x1 - x0) as u32;
                self.out.push(((s + n / 2) / n) as u8);
            }
            self.sums.fill(0);
        }
    }

    fn finish(self) -> Option<Vec<u8>> {
        (self.out.len() == self.pw * self.ph && self.aw > 0).then_some(self.out)
    }
}

/// Average a whole `aw x ah` plane into `pw x ph` (any sizes; an output
/// pixel covers at least one source pixel).
fn box_average_any(src: &[u8], aw: usize, ah: usize, pw: usize, ph: usize) -> Vec<u8> {
    let range = |i: usize, s: usize, d: usize| {
        let a = (i * s / d).min(s - 1);
        (a, ((i + 1) * s / d).clamp(a + 1, s))
    };
    let mut out = vec![0u8; pw * ph];
    out.par_chunks_mut(pw).enumerate().for_each(|(y, orow)| {
        let (r0, r1) = range(y, ah, ph);
        for (x, o) in orow.iter_mut().enumerate() {
            let (c0, c1) = range(x, aw, pw);
            let mut s = 0u32;
            for r in r0..r1 {
                s += src[r * aw + c0..r * aw + c1].iter().map(|&v| v as u32).sum::<u32>();
            }
            let n = ((r1 - r0) * (c1 - c0)) as u32;
            *o = ((s + n / 2) / n) as u8;
        }
    });
    out
}

/// What [`decode_jpeg_in_place`] derives from the JPEG header.
struct Plan {
    color_space: ColorSpace,
    invert: bool,
    /// The samples are still YCCK (see `DctHeader::ycck`).
    ycck: bool,
    scale_factors: (f32, f32),
    w: u32,
    h: u32,
}

/// The part of [`decode_jpeg_in_place`] after the JPEG samples are in `out`.
fn finish_in_place(
    obj: &ImageXObject<'_>,
    plan: Plan,
    mut info: RgbaInfo,
    alpha: Option<LumaData>,
    out: &mut [u8],
) -> Option<RgbaInfo> {
    // cf. the YCCK conversion of `decode_into` and the inversion of
    // `decode_planes`: both per sample, done per strip in `FusedJob::strip`
    // (in that order) while the strip is in cache, instead of two passes
    // over the whole buffer.
    let prepare = Prepare { ycck: plan.ycck, invert: plan.invert };

    // cf. `decode_alpha_parts`: no in-data alpha or colour key mask here.
    let matte = matte_rgb(obj, &plan.color_space)
        .filter(|_| alpha.as_ref().is_some_and(|a| (a.width, a.height) == (plan.w, plan.h)));

    // cf. `to_image`: an alpha plane of the wrong size fails the image.
    let alpha_plane = match &alpha {
        Some(a)
            if a.width > 0
                && a.height > 0
                && a.data.len() >= a.width as usize * a.height as usize =>
        {
            if a.width > plan.w || a.height > plan.h {
                // Bounded by the mask dictionary above; never happens.
                return None;
            }
            Some((&a.data[..], a.width as usize, a.height as usize))
        }
        Some(_) => return None,
        None => None,
    };
    info.interpolate = obj.interpolate || alpha.as_ref().is_some_and(|a| a.interpolate);

    let job = FusedJob {
        src: Source::InPlace(prepare),
        kind: SourceKind::Color { n: 4 },
        sw: plan.w as usize,
        sh: plan.h as usize,
        color_space: &plan.color_space,
        rendering_intent: obj.rendering_intent,
        transfer_function: obj.transfer_function.as_ref(),
        matte,
        alpha: alpha_plane,
        dw: plan.w as usize,
        dh: plan.h as usize,
    };
    job.run(out).then_some(info)
}

/// pdfrust: images of at least this many pixels decode their soft mask on
/// another thread while the colour data is being decoded.
const PREFETCH_MASK_MIN_PIXELS: u64 = 1 << 20;

/// The colour plane of an image after its samples were decoded.
enum Planes {
    /// Final gray values (`to_luma` and the transfer function are applied).
    Luma(Vec<u8>),
    /// Samples in the image colour space; still to be converted to RGB.
    Color(Vec<u8>),
}

struct ImageDecoder<'a, 'b> {
    obj: &'a ImageXObject<'b>,
    ctx: DecodeContext<'b>,
    target_dimension: Option<(u32, u32)>,
    color_key_mask: Option<SmallVec<[u16; 4]>>,
    decoded_color_key_mask: Option<LumaData>,
    /// pdfrust: the decoded `/SMask` (or `/Mask`) stream, if it was decoded
    /// ahead of time; `Some(None)` if that failed.
    mask: Option<Option<LumaData>>,
}

impl<'a, 'b> ImageDecoder<'a, 'b> {
    fn new(obj: &'a ImageXObject<'b>, target_dimension: Option<(u32, u32)>) -> Option<Self> {
        let dict = obj.stream.dict();
        let pixels = obj.width() as u64 * obj.height() as u64;
        // pdfrust: the mask of a large image is decoded in parallel with its
        // colour data. It is the same stream `decode_alpha` would decode (the
        // matte case reads `/SMask`, which is then also what `/SMask` or
        // `/Mask` resolves to), with the same parameters, so the result is
        // identical; it just no longer waits for the colour decode.
        let prefetch = pixels >= PREFETCH_MASK_MIN_PIXELS
            && dict.get::<u8>(SMASK_IN_DATA) != Some(1)
            && mask_stream(obj).is_some();

        let (ctx, mask) = if prefetch {
            let (ctx, mask) = rayon::join(
                || decode_context(obj, target_dimension),
                || decode_mask_stream(obj, target_dimension),
            );
            (ctx, Some(mask))
        } else {
            (decode_context(obj, target_dimension), None)
        };
        let ctx = ctx?;
        let color_key_mask = obj.stream.dict().get::<SmallVec<[u16; 4]>>(MASK);

        Some(Self {
            obj,
            ctx,
            target_dimension,
            color_key_mask,
            decoded_color_key_mask: None,
            mask,
        })
    }

    fn decode(mut self) -> Option<DecodedImage> {
        let mut image = self.decode_image()?;
        let alpha = self.decode_alpha(&mut image);

        Some(DecodedImage { image, alpha })
    }

    fn decode_image(&mut self) -> Option<ImageData> {
        match self.decode_planes()? {
            Planes::Luma(data) => Some(ImageData::Luma(LumaData {
                data,
                width: self.ctx.width,
                height: self.ctx.height,
                interpolate: self.obj.interpolate,
                scale_factors: self.ctx.scale_factors,
            })),
            Planes::Color(components) => {
                let mut rgb_data = self.convert_to_rgb(components)?;

                self.apply_transfer_function(&mut rgb_data);

                Some(ImageData::Rgb(rgb_data))
            }
        }
    }

    fn decode_planes(&mut self) -> Option<Planes> {
        let num_components = self.ctx.color_space.num_components() as usize;

        // To prevent a panic when calling the `chunks` method.
        if num_components == 0 {
            return None;
        }

        let component_ranges = self.ctx.color_space.component_ranges();
        let default_decode = self
            .ctx
            .color_space
            .default_decode_arr(self.ctx.bits_per_component as f32);
        let inverted_default_decode = self
            .ctx
            .color_space
            .inverted_default_decode_arr(self.ctx.bits_per_component as f32);
        let inverted_component_ranges = component_ranges
            .iter()
            .map(|(min, max)| (*max, *min))
            .collect::<SmallVec<[(f32, f32); 4]>>();
        let is_indexed = self.ctx.color_space.is_indexed();

        let direct_invert = if self.ctx.bits_per_component == 8
            && (self.ctx.decode_arr == component_ranges
                || is_indexed && self.ctx.decode_arr == default_decode)
        {
            Some(false)
        } else if self.ctx.bits_per_component == 8
            && (self.ctx.decode_arr == inverted_component_ranges
                || is_indexed && self.ctx.decode_arr == inverted_default_decode)
        {
            Some(true)
        } else {
            None
        };

        let mut components = if let Some(invert) = direct_invert {
            // This is actually the most common case, where the PDF is embedded
            // in such a way where we don't need to decode. In this case,
            // we can use the raw decoded component values directly.
            fix_image_length(
                self.ctx.decoded.data.to_mut(),
                self.ctx.width,
                &mut self.ctx.height,
                0,
                num_components,
            )?;

            if self.color_key_mask.is_some() {
                self.decoded_color_key_mask = self.decode_color_key_mask();
            }

            if invert {
                // pdfrust: parallel for large images.
                invert_samples(self.ctx.decoded.data.to_mut());
            }

            core::mem::take(&mut self.ctx.decoded.data).into_owned()
        } else {
            let mut components = decode_u8_samples(
                &self.ctx.decoded.data,
                self.ctx.width,
                self.ctx.height,
                &self.ctx.color_space,
                self.ctx.bits_per_component,
                &self.ctx.decode_arr,
            )?;

            fix_image_length(
                &mut components,
                self.ctx.width,
                &mut self.ctx.height,
                0,
                num_components,
            )?;

            components
        };

        if self
            .obj
            .transfer_function
            .as_ref()
            .is_none_or(|t| matches!(t, ActiveTransferFunction::Single(_)))
            && self.ctx.color_space.to_luma(&mut components).is_some()
        {
            if let Some(transfer_function) = &self.obj.transfer_function {
                transfer_function.apply_to(&mut components);
            }

            return Some(Planes::Luma(components));
        }

        Some(Planes::Color(components))
    }

    fn convert_to_rgb(&self, mut decoded: Vec<u8>) -> Option<RgbData> {
        let converted = if let Some(intent) = self.obj.rendering_intent {
            let mut output = vec![0; self.ctx.width as usize * self.ctx.height as usize * 3];
            if self
                .ctx
                .color_space
                .convert_with_intent(&decoded, &mut output, intent)
                .is_some()
            {
                decoded = output;
                true
            } else {
                false
            }
        } else {
            false
        };
        if !converted
            && self
                .ctx
                .color_space
                .convert_in_place(&mut decoded)
                .is_none()
        {
            let mut output = vec![0; self.ctx.width as usize * self.ctx.height as usize * 3];
            self.ctx.color_space.convert(&decoded, &mut output)?;
            decoded = output;
        }

        Some(RgbData {
            data: decoded,
            width: self.ctx.width,
            height: self.ctx.height,
            interpolate: self.obj.interpolate,
            scale_factors: self.ctx.scale_factors,
        })
    }

    fn apply_transfer_function(&self, rgb_data: &mut RgbData) {
        if let Some(transfer_function) = &self.obj.transfer_function {
            transfer_function.apply_to(&mut rgb_data.data);
        }
    }

    fn decode_alpha(&mut self, image: &mut ImageData) -> Option<LumaData> {
        let (alpha, matte) = self.decode_alpha_parts();
        if let (Some(alpha), Some(matte_rgb)) = (&alpha, matte) {
            unpremultiply(image, &alpha.data, &matte_rgb);
        }

        alpha
    }

    /// The alpha channel and, if the colour has to be un-premultiplied
    /// against a matte colour (`/Matte`), that colour in RGB. The alpha
    /// channel then has the same size as the colour plane.
    fn decode_alpha_parts(&mut self) -> (Option<LumaData>, Option<[u8; 3]>) {
        if let Some(matte_rgb) = self.matte_rgb() {
            // The mask is the `/SMask` stream (the matte is read from it).
            match self.take_mask() {
                Some(alpha)
                    if alpha.width == self.ctx.width && alpha.height == self.ctx.height =>
                {
                    return (Some(alpha), Some(matte_rgb));
                }
                // Upstream decodes the same stream once more below; reuse it.
                other => self.mask = Some(other),
            }
        }

        (self.decode_alpha_plain(), None)
    }

    fn decode_alpha_plain(&mut self) -> Option<LumaData> {
        // If the alpha channel is invalid, return no alpha so the main image can
        // still be returned (see PDFJS-19611).
        let dict = self.obj.stream.dict();

        if let Some(1) = dict.get::<u8>(SMASK_IN_DATA) {
            let mut data = self
                .ctx
                .decoded
                .image_data
                .as_mut()
                .and_then(|image| image.alpha.take())?;
            fix_image_length(&mut data, self.ctx.width, &mut self.ctx.height, 0, 1)?;

            Some(LumaData {
                data,
                width: self.ctx.width,
                height: self.ctx.height,
                interpolate: self.obj.interpolate,
                scale_factors: self.ctx.scale_factors,
            })
            // Note: `SMASK` field takes precedence over `MASK`, so order matters here.
        } else if mask_stream(self.obj).is_some() {
            self.take_mask()
        } else if self.color_key_mask.is_some() {
            self.decoded_color_key_mask
                .take()
                .or_else(|| self.decode_color_key_mask())
        } else {
            None
        }
    }

    /// The decoded `/SMask` (or `/Mask`) stream.
    fn take_mask(&mut self) -> Option<LumaData> {
        match self.mask.take() {
            Some(prefetched) => prefetched,
            None => decode_mask_stream(self.obj, self.target_dimension),
        }
    }

    fn matte_rgb(&self) -> Option<[u8; 3]> {
        matte_rgb(self.obj, &self.ctx.color_space)
    }

    fn decode_color_key_mask(&self) -> Option<LumaData> {
        let color_key_mask = self.color_key_mask.as_deref()?;
        let num_components = self.ctx.color_space.num_components() as usize;
        let components = unpack_samples(
            &self.ctx.decoded.data,
            self.ctx.width,
            self.ctx.height,
            num_components,
            self.ctx.bits_per_component,
        )?;
        // pdfrust: one value per pixel the data has (the size is untrusted).
        let mut data = Vec::with_capacity(components.len() / num_components.max(1));

        for pixel in components.chunks_exact(num_components) {
            let mut value = 0;

            for (component, min_max) in pixel.iter().zip(color_key_mask.as_chunks::<2>().0) {
                if *component > min_max[1] || *component < min_max[0] {
                    value = 255;
                }
            }

            data.push(value);
        }

        let mut height = self.ctx.height;
        fix_image_length(&mut data, self.ctx.width, &mut height, 0, 1)?;

        Some(LumaData {
            data,
            width: self.ctx.width,
            height,
            interpolate: self.obj.interpolate,
            scale_factors: self.ctx.scale_factors,
        })
    }

    /// pdfrust: the fused path. Same steps as [`Self::decode`] plus the
    /// composition pdfrust-scene does on the result (`to_image` /
    /// `compose_rgba`), but the colour conversion, transfer function, matte
    /// and premultiplication run per strip of rows straight into the
    /// caller's buffer, without a full-size RGB intermediate.
    fn decode_rgba8<'c>(
        mut self,
        alloc: impl FnOnce(&RgbaInfo) -> Option<(&'c mut [u8], bool)>,
    ) -> Option<RgbaInfo> {
        let planes = self.decode_planes()?;
        // The colour plane has the size the context has now; decoding an
        // in-data alpha channel below may still change `ctx.height`.
        let (w, h) = (self.ctx.width, self.ctx.height);
        let scale_factors = self.ctx.scale_factors;
        let n = self.ctx.color_space.num_components() as usize;

        let (src, kind) = match &planes {
            Planes::Luma(data) => (data.as_slice(), SourceKind::Luma),
            Planes::Color(data) => {
                // `convert_to_rgb` converts in place when the colour space
                // supports that. For anything but 3 components that would
                // leave a buffer that is not RGB, which only the
                // non-fused path reproduces.
                if n != 3 && self.ctx.color_space.convert_in_place(&mut []).is_some() {
                    return None;
                }
                (data.as_slice(), SourceKind::Color { n })
            }
        };

        let (alpha, matte) = self.decode_alpha_parts();

        // cf. `to_image` in pdfrust-scene's record.rs.
        let interpolate = self.obj.interpolate || alpha.as_ref().is_some_and(|a| a.interpolate);
        if w == 0 || h == 0 {
            return None;
        }
        let (tw, th) = match &alpha {
            Some(a) => (w.max(a.width), h.max(a.height)),
            None => (w, h),
        };
        let src_n = match kind {
            SourceKind::Luma => 1,
            SourceKind::Color { n } => n,
        };
        if src.len() < w as usize * h as usize * src_n {
            return None;
        }
        let alpha_plane = match &alpha {
            Some(a)
                if a.width > 0
                    && a.height > 0
                    && a.data.len() >= a.width as usize * a.height as usize =>
            {
                Some((&a.data[..], a.width as usize, a.height as usize))
            }
            Some(_) => return None,
            None => None,
        };

        let info = RgbaInfo {
            width: tw,
            height: th,
            color_width: w,
            color_height: h,
            scale_factors,
            interpolate,
        };
        // Every byte is written below, zeroed or not.
        let (out, _zeroed) = alloc(&info)?;
        if out.len() != tw as usize * th as usize * 4 {
            return None;
        }

        let job = FusedJob {
            src: Source::Slice(src),
            kind,
            sw: w as usize,
            sh: h as usize,
            color_space: &self.ctx.color_space,
            rendering_intent: self.obj.rendering_intent,
            transfer_function: self.obj.transfer_function.as_ref(),
            matte,
            alpha: alpha_plane,
            dw: tw as usize,
            dh: th as usize,
        };
        job.run(out).then_some(info)
    }
}

/// The matte colour of the soft mask, if the image has to be
/// un-premultiplied (cf. upstream `resolve_matte`).
fn matte_rgb(obj: &ImageXObject<'_>, color_space: &ColorSpace) -> Option<[u8; 3]> {
    let s_mask = obj.stream.dict().get::<Stream<'_>>(SMASK)?;
    let matte = s_mask.dict().get::<ColorComponents>(MATTE)?;

    if matte.len() != color_space.num_components() as usize {
        return None;
    }

    // In theory, matte needs to be applied in the image's original color space,
    // but we always do it in RGB for now.
    let mut matte_rgb = [0_u8; 3];
    if let Some(intent) = obj.rendering_intent {
        let encoded = color_space.encode_values(&matte);
        color_space.convert_with_intent(&encoded, &mut matte_rgb, intent);
    } else {
        color_space.convert_values(&matte, &mut matte_rgb);
    }

    Some(matte_rgb)
}

/// The `/SMask` stream of the image, or else its `/Mask` stream.
fn mask_stream<'a>(obj: &ImageXObject<'a>) -> Option<Stream<'a>> {
    let dict = obj.stream.dict();
    dict.get::<Stream<'_>>(SMASK)
        .or_else(|| dict.get::<Stream<'_>>(MASK))
}

/// Decode [`mask_stream`] like upstream's `decode_alpha` does.
fn decode_mask_stream(
    obj: &ImageXObject<'_>,
    target_dimension: Option<(u32, u32)>,
) -> Option<LumaData> {
    let s_mask = mask_stream(obj)?;
    let mask = ImageXObject::new_mask(&s_mask, &obj.warning_sink, &obj.cache)?;

    decode_mask(&mask, target_dimension).map(|decoded| decoded.luma)
}

pub(super) fn unpremultiply(image: &mut ImageData, alpha: &[u8], matte_rgb: &[u8]) {
    match image {
        ImageData::Rgb(rgb) => unpremultiply_rgb(&mut rgb.data, alpha, matte_rgb),
        ImageData::Luma(luma) => unpremultiply_luma(&mut luma.data, alpha, matte_rgb[0]),
    }
}

/// pdfrust: parallel for large images; per pixel as before.
fn unpremultiply_rgb(data: &mut [u8], alpha: &[u8], matte_rgb: &[u8]) {
    fn serial(data: &mut [u8], alpha: &[u8], matte_rgb: &[u8]) {
        for (pixel, &a) in data.as_chunks_mut::<3>().0.iter_mut().zip(alpha.iter()) {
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

    // Only whole pixels that have an alpha value are touched.
    let pixels = (data.len() / 3).min(alpha.len());
    if pixels * 3 >= PARALLEL_MIN_BYTES {
        let chunk = super::chunk_len(3) / 3;
        data[..pixels * 3]
            .par_chunks_mut(chunk * 3)
            .zip(alpha[..pixels].par_chunks(chunk))
            .for_each(|(data, alpha)| serial(data, alpha, matte_rgb));
    } else {
        serial(data, alpha, matte_rgb);
    }
}

fn unpremultiply_luma(data: &mut [u8], alpha: &[u8], m: u8) {
    fn serial(data: &mut [u8], alpha: &[u8], m: u8) {
        let m = m as f32;
        for (c, &a) in data.iter_mut().zip(alpha.iter()) {
            if a == 0 {
                continue;
            }
            let inv_alpha = 255.0 / a as f32;
            *c = (m + (*c as f32 - m) * inv_alpha) as u8;
        }
    }

    let pixels = data.len().min(alpha.len());
    if pixels >= PARALLEL_MIN_BYTES {
        let chunk = super::chunk_len(1);
        data[..pixels]
            .par_chunks_mut(chunk)
            .zip(alpha[..pixels].par_chunks(chunk))
            .for_each(|(data, alpha)| serial(data, alpha, m));
    } else {
        serial(data, alpha, m);
    }
}

#[derive(Clone, Copy)]
enum SourceKind {
    /// Final gray values.
    Luma,
    /// `n` samples per pixel in the image colour space.
    Color { n: usize },
}

/// Output pixels per strip of the fused path (256 KB of RGBA, so that the
/// samples, the RGB scratch and the output of a strip stay in the L2 cache).
const STRIP_PIXELS: usize = 1 << 16;

/// Where the colour samples of a [`FusedJob`] are.
#[derive(Clone, Copy)]
enum Source<'j> {
    /// A separate buffer of `sw * sh` pixels.
    Slice(&'j [u8]),
    /// In the output buffer itself, 4 samples per pixel at the position of
    /// the pixel (`sw == dw`, `sh == dh`, 4 components), still to be
    /// prepared as given.
    InPlace(Prepare),
}

/// Per-sample steps still to apply to in-place JPEG samples.
#[derive(Clone, Copy, Default, Debug)]
struct Prepare {
    /// YCCK to CMYK (`hayro_syntax::object::stream::ycck_to_cmyk`).
    ycck: bool,
    /// `255 - v` (`/Decode [1 0 1 0 1 0 1 0]`, cf. `invert_samples`).
    invert: bool,
}

/// The fused colour conversion and composition of one image.
pub(super) struct FusedJob<'j> {
    src: Source<'j>,
    kind: SourceKind,
    sw: usize,
    sh: usize,
    color_space: &'j ColorSpace,
    rendering_intent: Option<RenderingIntent>,
    transfer_function: Option<&'j ActiveTransferFunction>,
    matte: Option<[u8; 3]>,
    /// The alpha plane and its size; with a matte, it has the size of the
    /// colour plane.
    alpha: Option<(&'j [u8], usize, usize)>,
    dw: usize,
    dh: usize,
}

/// Per-thread scratch buffers of the fused path.
#[derive(Default)]
struct Scratch {
    samples: Vec<u8>,
    rgb: Vec<u8>,
}

impl FusedJob<'_> {
    /// Fill `out` (`dw * dh * 4` bytes). `false` if the colour conversion
    /// failed (the non-fused path then fails as well).
    fn run(&self, out: &mut [u8]) -> bool {
        let same = self.dw == self.sw && self.dh == self.sh;
        let xmap: Vec<usize> = if same {
            Vec::new()
        } else {
            (0..self.dw)
                .map(|x| (x * self.sw / self.dw).min(self.sw - 1))
                .collect()
        };
        let amap: Vec<usize> = match self.alpha {
            Some((_, aw, ah)) if aw != self.dw || ah != self.dh => (0..self.dw)
                .map(|x| (x * aw / self.dw).min(aw - 1))
                .collect(),
            _ => Vec::new(),
        };
        let strip_rows = (STRIP_PIXELS / self.dw).max(1);

        out.par_chunks_mut(strip_rows * self.dw * 4)
            .enumerate()
            .map_init(Scratch::default, |scratch, (i, strip)| {
                self.strip(i * strip_rows, strip, same, &xmap, &amap, scratch)
            })
            .all(|ok| ok)
    }

    /// Source row of output row `y` (cf. `compose_rgba`).
    fn source_row(&self, y: usize, same: bool) -> usize {
        if same {
            y
        } else {
            (y * self.sh / self.dh).min(self.sh - 1)
        }
    }

    fn strip(
        &self,
        y0: usize,
        out: &mut [u8],
        same: bool,
        xmap: &[usize],
        amap: &[usize],
        scratch: &mut Scratch,
    ) -> bool {
        let rows = out.len() / (self.dw * 4);
        let r0 = self.source_row(y0, same);
        let r1 = self.source_row(y0 + rows - 1, same) + 1;

        // The colour rows `r0..r1`, final: RGB (3 bytes) or gray (1 byte),
        // either still in `src` (gray without matte) or in `scratch.rgb`.
        let matte = match (self.matte, self.alpha) {
            (Some(matte), Some((a, _, _))) => Some((matte, &a[r0 * self.sw..r1 * self.sw])),
            _ => None,
        };
        let n = match (self.kind, self.src) {
            (SourceKind::Luma, Source::Slice(src)) => {
                if matte.is_some() {
                    scratch.rgb.clear();
                    scratch
                        .rgb
                        .extend_from_slice(&src[r0 * self.sw..r1 * self.sw]);
                }
                1
            }
            (SourceKind::Luma, Source::InPlace(_)) => return false,
            (SourceKind::Color { n }, src) => {
                let (samples, prepare) = match src {
                    Source::Slice(src) => (&src[r0 * self.sw * n..r1 * self.sw * n], Prepare::default()),
                    // The strip's own pixels (`r0..r1` are its rows).
                    Source::InPlace(prepare) => (&out[..], prepare),
                };
                let pixels = (r1 - r0) * self.sw;
                // cf. `convert_to_rgb`.
                scratch.samples.clear();
                scratch.samples.extend_from_slice(samples);
                if prepare.ycck {
                    hayro_syntax::object::stream::ycck_to_cmyk(&mut scratch.samples);
                }
                if prepare.invert {
                    for v in scratch.samples.iter_mut() {
                        *v = 255 - *v;
                    }
                }
                let mut converted_intent = false;
                if let Some(intent) = self.rendering_intent {
                    scratch.rgb.clear();
                    scratch.rgb.resize(pixels * 3, 0);
                    if self
                        .color_space
                        .convert_with_intent(&scratch.samples, &mut scratch.rgb, intent)
                        .is_some()
                    {
                        converted_intent = true;
                    }
                }
                if !converted_intent {
                    if self
                        .color_space
                        .convert_in_place(&mut scratch.samples)
                        .is_some()
                    {
                        // Only reached for 3 components (see `decode_rgba8`).
                        core::mem::swap(&mut scratch.samples, &mut scratch.rgb);
                    } else {
                        scratch.rgb.clear();
                        scratch.rgb.resize(pixels * 3, 0);
                        if self
                            .color_space
                            .convert(&scratch.samples, &mut scratch.rgb)
                            .is_none()
                        {
                            return false;
                        }
                    }
                }
                // cf. `apply_transfer_function`.
                if let Some(tf) = self.transfer_function {
                    tf.apply_to(&mut scratch.rgb);
                }
                3
            }
        };

        // cf. `unpremultiply`; with a matte the alpha plane has the size of
        // the colour plane.
        if let Some((matte, alpha)) = matte {
            if n == 3 {
                unpremultiply_rgb(&mut scratch.rgb, alpha, &matte);
            } else {
                unpremultiply_luma(&mut scratch.rgb, alpha, matte[0]);
            }
        }
        let plane: &[u8] = match (self.kind, self.src) {
            (SourceKind::Luma, Source::Slice(src)) if matte.is_none() => {
                &src[r0 * self.sw..r1 * self.sw]
            }
            _ => &scratch.rgb,
        };

        // cf. `compose_rgba`.
        for (row_index, row) in out.chunks_exact_mut(self.dw * 4).enumerate() {
            let y = y0 + row_index;
            let sy = self.source_row(y, same) - r0;
            let srow = &plane[sy * self.sw * n..(sy + 1) * self.sw * n];
            let px = row.as_chunks_mut::<4>().0;
            match (n, same) {
                (3, true) => {
                    for (d, s) in px.iter_mut().zip(srow.as_chunks::<3>().0) {
                        *d = [s[0], s[1], s[2], 255];
                    }
                }
                (3, false) => {
                    for (d, &sx) in px.iter_mut().zip(xmap) {
                        *d = [srow[sx * 3], srow[sx * 3 + 1], srow[sx * 3 + 2], 255];
                    }
                }
                (_, true) => {
                    for (d, &g) in px.iter_mut().zip(srow) {
                        *d = [g, g, g, 255];
                    }
                }
                (_, false) => {
                    for (d, &sx) in px.iter_mut().zip(xmap) {
                        let g = srow[sx];
                        *d = [g, g, g, 255];
                    }
                }
            }
            if let Some((a, aw, ah)) = self.alpha {
                let ay = (y * ah / self.dh).min(ah - 1);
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

        true
    }
}

#[cfg(test)]
mod in_place_tests {
    use super::*;

    fn noise(len: usize, seed: u32) -> Vec<u8> {
        (0..len as u32)
            .map(|i| (i.wrapping_add(seed).wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect()
    }

    /// The in-place variant (samples in the output buffer, as the JPEG path
    /// leaves them) gives the same pixels as the generic one (samples in a
    /// separate buffer).
    #[test]
    fn in_place_matches_separate_source() {
        let cmyk = ColorSpace::device_cmyk();
        for (w, h) in [(1, 1), (7, 3), (257, 259), (1031, 771)] {
            let src = noise(w * h * 4, (w * h) as u32);
            // The samples after the whole-buffer YCCK and inversion passes.
            let prepared: Vec<(bool, bool, Vec<u8>)> = [(true, false), (false, true), (true, true)]
                .into_iter()
                .map(|(ycck, invert)| {
                    let mut passes = src.clone();
                    if ycck {
                        hayro_syntax::object::stream::ycck_to_cmyk(&mut passes);
                    }
                    if invert {
                        invert_samples(&mut passes);
                    }
                    (ycck, invert, passes)
                })
                .collect();
            for alpha_size in [None, Some((w, h)), Some((w.div_ceil(2), h)), Some((w, h.div_ceil(3)))] {
                let alpha = alpha_size.map(|(aw, ah)| (noise(aw * ah, 9), aw, ah));
                for matte in [None, Some([30_u8, 140, 250])] {
                    // A matte only comes with an alpha plane of the image size.
                    let matte = matte.filter(|_| alpha_size == Some((w, h)));
                    let job = |src| FusedJob {
                        src,
                        kind: SourceKind::Color { n: 4 },
                        sw: w,
                        sh: h,
                        color_space: &cmyk,
                        rendering_intent: None,
                        transfer_function: None,
                        matte,
                        alpha: alpha.as_ref().map(|(a, aw, ah)| (&a[..], *aw, *ah)),
                        dw: w,
                        dh: h,
                    };
                    let mut separate = vec![0xA5; w * h * 4];
                    assert!(job(Source::Slice(&src)).run(&mut separate));
                    let mut in_place = src.clone();
                    assert!(job(Source::InPlace(Prepare::default())).run(&mut in_place));
                    assert!(separate == in_place, "{w}x{h} {alpha_size:?} {matte:?}");

                    // YCCK conversion and inversion per strip equal the
                    // whole-buffer passes they replaced (YCCK, then invert,
                    // then the conversion).
                    for (ycck, invert, passes) in &prepared {
                        let (ycck, invert) = (*ycck, *invert);
                        let mut expected = vec![0x5A; w * h * 4];
                        assert!(job(Source::Slice(passes)).run(&mut expected));
                        let mut fused = src.clone();
                        assert!(job(Source::InPlace(Prepare { ycck, invert })).run(&mut fused));
                        assert!(expected == fused, "{w}x{h} {alpha_size:?} {matte:?} ycck {ycck} invert {invert}");
                    }
                }
            }
        }
    }
}
