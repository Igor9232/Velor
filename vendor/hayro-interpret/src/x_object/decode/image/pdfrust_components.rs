//! pdfrust: an image's samples in its own colour space, for print-production
//! tools (output preview, separations). Not used while pages are rendered.
//!
//! The steps are those of `decode_planes` (and `decode_alpha_plain`) without
//! the conversion to gray or RGB: the samples come out as the colour space
//! has them (`/Decode` applied, normalized to 0..255 over the component
//! ranges, YCCK converted to CMYK, indices for `Indexed`). The colour key
//! mask (`/Mask` array) and `/Matte` are not applied.

use super::super::{decode_context, decode_u8_samples, fix_image_length, invert_samples};
use super::{decode_mask_stream, direct_invert, preview_alpha};
use crate::RasterImage;
use crate::color::{ColorSpace, ImageComponents};
use crate::x_object::image::ImageXObject;
use hayro_syntax::object::dict::keys::*;

impl RasterImage<'_> {
    /// pdfrust: the image's samples in its colour space (see
    /// [`ImageComponents`]). With `reduced`, a baseline JPEG gives its DC
    /// image (1/8 of the size, about 60 times less work and memory) and its
    /// soft mask reduced to the same size; other images, and JPEGs that have
    /// no DC image, are decoded completely. `None` if the image cannot be
    /// decoded.
    pub fn decode_components(&self, reduced: bool) -> Option<ImageComponents> {
        if reduced {
            if let Some(c) = decode_dc(&self.0) {
                return Some(c);
            }
        }
        decode_full(&self.0)
    }
}

fn decode_full(obj: &ImageXObject<'_>) -> Option<ImageComponents> {
    let mut ctx = decode_context(obj, None)?;
    let n = ctx.color_space.num_components() as usize;
    if n == 0 {
        return None;
    }
    let invert = direct_invert(&ctx.color_space, ctx.bits_per_component, &ctx.decode_arr);
    let data = match invert {
        Some(invert) => {
            fix_image_length(ctx.decoded.data.to_mut(), ctx.width, &mut ctx.height, 0, n)?;
            if invert {
                invert_samples(ctx.decoded.data.to_mut());
            }
            core::mem::take(&mut ctx.decoded.data).into_owned()
        }
        None => {
            let mut c = decode_u8_samples(
                &ctx.decoded.data,
                ctx.width,
                ctx.height,
                &ctx.color_space,
                ctx.bits_per_component,
                &ctx.decode_arr,
            )?;
            fix_image_length(&mut c, ctx.width, &mut ctx.height, 0, n)?;
            c
        }
    };
    let dict = obj.stream.dict();
    let alpha = if dict.get::<u8>(SMASK_IN_DATA) == Some(1) {
        ctx.decoded.image_data.as_mut().and_then(|i| i.alpha.take()).map(|mut a| {
            let mut h = ctx.height;
            let _ = fix_image_length(&mut a, ctx.width, &mut h, 0, 1);
            (a, ctx.width, h)
        })
    } else {
        decode_mask_stream(obj, None).map(|l| (l.data, l.width, l.height))
    };
    Some(ImageComponents {
        data,
        components: n,
        width: ctx.width,
        height: ctx.height,
        color_space: ctx.color_space,
        alpha,
        reduced: false,
    })
}

/// The DC image of a baseline JPEG (cf. `decode_image_rgba8_preview`).
fn decode_dc(obj: &ImageXObject<'_>) -> Option<ImageComponents> {
    use hayro_syntax::Filter;
    use hayro_syntax::object::Array;
    use hayro_syntax::object::stream::{ImageColorSpace, ImageDecodeParams};
    use smallvec::SmallVec;

    let dict = obj.stream.dict();
    let filters = obj.stream.filters();
    let skip = usize::from(filters.first() == Some(&Filter::Crypt));
    if filters.len() != skip + 1
        || filters[skip] != Filter::DctDecode
        || dict.get::<u8>(SMASK_IN_DATA) == Some(1)
    {
        return None;
    }
    let (pw, ph) = (obj.width().div_ceil(8), obj.height().div_ceil(8));
    let params = ImageDecodeParams {
        is_indexed: false,
        bpc: dict.get::<u8>(BPC).or_else(|| dict.get::<u8>(BITS_PER_COMPONENT)),
        num_components: obj.color_space.as_ref().map(|c| c.num_components()),
        target_dimension: None,
        width: obj.width(),
        height: obj.height(),
    };
    let mut samples: Vec<u8> = Vec::new();
    let mut header_cs = None;
    let (header, alpha) = rayon::join(
        || {
            let samples = &mut samples;
            let header_cs = &mut header_cs;
            obj.stream.decode_dct_dc_into(&params, true, |h| {
                if (h.width, h.height) != (pw, ph) || h.components == 0 {
                    return None;
                }
                *header_cs = Some(h.color_space);
                *samples = vec![0; h.byte_len()];
                Some((&mut samples[..], true))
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
    if header.ycck {
        hayro_syntax::object::stream::ycck_to_cmyk(&mut samples);
    }
    let decode_arr = dict
        .get::<Array<'_>>(D)
        .or_else(|| dict.get::<Array<'_>>(DECODE))
        .map(|a| a.iter::<(f32, f32)>().collect::<SmallVec<[(f32, f32); 4]>>())
        .unwrap_or(color_space.default_decode_arr(8.0));
    if direct_invert(&color_space, 8, &decode_arr)? {
        invert_samples(&mut samples);
    }
    Some(ImageComponents {
        data: samples,
        components: n,
        width: pw,
        height: ph,
        color_space,
        alpha: alpha.map(|a| (a, pw, ph)),
        reduced: true,
    })
}
