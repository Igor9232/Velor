use super::{
    DecodeContext, PARALLEL_MIN_BYTES, decode_context, fix_image_length, invert_samples,
    unpack_samples,
};
use crate::LumaData;
use crate::function::interpolate;
use crate::x_object::image::{ImageKind, ImageXObject};
use rayon::prelude::*;
use std::sync::LazyLock;

static BILEVEL_MASK_LUT: LazyLock<Box<[u64; 256]>> = LazyLock::new(|| {
    let mut lut = Box::new([0; 256]);
    for (byte, expanded) in lut.iter_mut().enumerate() {
        let mut pixels = [0; 8];
        for (bit, pixel) in pixels.iter_mut().enumerate() {
            *pixel = if byte & (0x80 >> bit) != 0 { 255 } else { 0 };
        }
        *expanded = u64::from_ne_bytes(pixels);
    }
    lut
});

pub(crate) struct DecodedMask {
    pub(crate) luma: LumaData,
}

pub(crate) fn decode_mask(
    obj: &ImageXObject<'_>,
    target_dimension: Option<(u32, u32)>,
) -> Option<DecodedMask> {
    let ctx = decode_context(obj, target_dimension)?;
    let width = ctx.width;
    let scale_factors = ctx.scale_factors;

    // Note: The semantics between "normal" soft masks (i.e. masks defined in
    // the graphics state or via `Mask`/`SMask` are inverted compared to
    // stencil masks (defined via `ImageMask`). The former match the semantics
    // of normal alpha images, where 0 stands for invisible and MAX stands for
    // fully opaque. For stencil masks, it's the other way around: 1 means the
    // paint is visible, while 0 means it's invisible.
    let invert = obj.kind == ImageKind::StencilMask;
    let (data, height) = decode_mask_data(ctx, invert)?;

    Some(DecodedMask {
        luma: LumaData {
            data,
            width,
            height,
            interpolate: obj.interpolate,
            scale_factors,
        },
    })
}

fn decode_mask_data(mut ctx: DecodeContext<'_>, invert: bool) -> Option<(Vec<u8>, u32)> {
    let default_decode = ctx
        .color_space
        .default_decode_arr(ctx.bits_per_component as f32);
    let inverted_default = ctx
        .color_space
        .inverted_default_decode_arr(ctx.bits_per_component as f32);

    let bilevel_fast_path = ctx.bits_per_component == 1
        && ctx.color_space.num_components() == 1
        && (ctx.decode_arr.as_slice() == default_decode.as_slice()
            || ctx.decode_arr.as_slice() == inverted_default.as_slice());
    let fast_path = ctx.bits_per_component == 8
        && (ctx.decode_arr.as_slice() == default_decode.as_slice()
            || ctx.decode_arr.as_slice() == inverted_default.as_slice());

    let mut data = if bilevel_fast_path {
        decode_bilevel_mask_data(
            &ctx,
            invert ^ (ctx.decode_arr.as_slice() == inverted_default.as_slice()),
        )
    } else if fast_path {
        let mut decoded = ctx.decoded.data;
        let should_invert = invert ^ (ctx.decode_arr.as_slice() == inverted_default.as_slice());
        if should_invert {
            // pdfrust: parallel for large masks.
            invert_samples(decoded.to_mut());
        }

        decoded.into_owned()
    } else {
        let num_components = ctx.color_space.num_components() as usize;
        let components = unpack_samples(
            &ctx.decoded.data,
            ctx.width,
            ctx.height,
            num_components,
            ctx.bits_per_component,
        )?;

        let source_max = 2.0_f32.powi(ctx.bits_per_component as i32) - 1.0;
        decode_mask_components(&components, num_components, &ctx.decode_arr, source_max, invert)
    };

    fix_image_length(
        &mut data,
        ctx.width,
        &mut ctx.height,
        0,
        ctx.color_space.num_components() as usize,
    )?;

    Some((data, ctx.height))
}

/// The general mask path: decode array, optional inversion, to 8 bits.
pub(super) fn decode_mask_components(
    components: &[u16],
    num_components: usize,
    decode_arr: &[(f32, f32)],
    source_max: f32,
    invert: bool,
) -> Vec<u8> {
    fn serial(
        components: &[u16],
        out: &mut [u8],
        num_components: usize,
        decode_arr: &[(f32, f32)],
        source_max: f32,
        invert: bool,
    ) -> usize {
        let mut written = 0;
        for pixel in components.chunks(num_components) {
            for (component, (decode_min, decode_max)) in pixel.iter().zip(decode_arr) {
                let value =
                    interpolate(*component as f32, 0.0, source_max, *decode_min, *decode_max);
                let value = if invert { 1.0 - value } else { value };
                out[written] = (value * 255.0 + 0.5) as u8;
                written += 1;
            }
        }
        written
    }

    // A pixel yields one value per component that has a decode range, so with
    // a short decode array the output is shorter than the input. pdfrust: the
    // parallel path is only taken when every component has one.
    let mut decoded = vec![0; components.len()];
    if components.len() >= PARALLEL_MIN_BYTES && decode_arr.len() >= num_components {
        let chunk = super::chunk_len(num_components);
        decoded
            .par_chunks_mut(chunk)
            .zip(components.par_chunks(chunk))
            .for_each(|(out, components)| {
                serial(components, out, num_components, decode_arr, source_max, invert);
            });
    } else {
        let written = serial(
            components,
            &mut decoded,
            num_components,
            decode_arr,
            source_max,
            invert,
        );
        decoded.truncate(written);
    }

    decoded
}

pub(super) fn decode_bilevel_mask_data(ctx: &DecodeContext<'_>, should_invert: bool) -> Vec<u8> {
    bilevel_rows(
        ctx.decoded.data.as_ref(),
        ctx.width as usize,
        ctx.height as usize,
        should_invert,
    )
}

pub(super) fn bilevel_rows(data: &[u8], width: usize, height: usize, should_invert: bool) -> Vec<u8> {
    let row_bytes = width.div_ceil(8);

    let xor_mask = if should_invert { u64::MAX } else { 0 };
    let full_bytes = width / 8;
    let tail_bits = width % 8;
    let lut = &**BILEVEL_MASK_LUT;

    // Appends the expansion of one row (fewer bytes for a truncated last row).
    let expand_row = |row: &[u8], out: &mut Vec<u8>| {
        // To avoid repeatedly calling `extend`, which turns out to be very
        // expensive.
        let mut buffer = [[0; 8]; 32];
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
    };

    if row_bytes == 0 {
        return Vec::new();
    }

    // pdfrust: every complete row expands to exactly `width` bytes, so large
    // masks are expanded in parallel bands of complete rows; a truncated last
    // row is appended afterwards, as before.
    let full_rows = (data.len() / row_bytes).min(height);
    // pdfrust: never more than the rows the data has (the size is untrusted).
    let mut out = Vec::with_capacity(width.saturating_mul(height.min(full_rows + 1)));
    if full_rows * width >= PARALLEL_MIN_BYTES && width > 0 {
        // A complete row: `full_bytes` bytes of 8 pixels, then the tail bits.
        let expand_full_row = |(row, out): (&[u8], &mut [u8])| {
            let (pixels, tail) = out.split_at_mut(full_bytes * 8);
            for (expanded, &byte) in pixels.as_chunks_mut::<8>().0.iter_mut().zip(&row[..full_bytes]) {
                *expanded = (lut[byte as usize] ^ xor_mask).to_ne_bytes();
            }
            if tail_bits != 0 {
                let expanded = (lut[row[full_bytes] as usize] ^ xor_mask).to_ne_bytes();
                tail.copy_from_slice(&expanded[..tail_bits]);
            }
        };
        out.resize(full_rows * width, 0);
        out.par_chunks_mut(width)
            .zip(data[..full_rows * row_bytes].par_chunks(row_bytes))
            .for_each(|(out, row)| expand_full_row((row, out)));
    } else {
        for row in data[..full_rows * row_bytes].chunks(row_bytes) {
            expand_row(row, &mut out);
        }
    }

    if full_rows < height {
        if let Some(row) = data.get(full_rows * row_bytes..).filter(|r| !r.is_empty()) {
            expand_row(row, &mut out);
        }
    }

    out
}
