mod image;
mod mask;
#[cfg(test)]
mod pdfrust_tests;

pub(crate) use image::{DecodedImage, decode_image, decode_image_rgba8, decode_image_rgba8_preview};
pub(crate) use mask::{DecodedMask, decode_mask};

use rayon::prelude::*;

/// pdfrust: full-image passes over buffers of at least this many bytes run in
/// parallel chunks (see README.pdfrust.md). Every pass is per sample or per
/// pixel, so the result does not depend on the chunking.
pub(super) const PARALLEL_MIN_BYTES: usize = 1 << 20;
/// Approximate chunk size of those passes.
const PARALLEL_CHUNK_BYTES: usize = 1 << 18;

/// A chunk length close to [`PARALLEL_CHUNK_BYTES`] that is a multiple of `unit`.
fn chunk_len(unit: usize) -> usize {
    let unit = unit.max(1);
    (PARALLEL_CHUNK_BYTES / unit).max(1) * unit
}

/// `v = 255 - v` for every byte.
pub(super) fn invert_samples(data: &mut [u8]) {
    fn serial(data: &mut [u8]) {
        for value in data {
            *value = 255 - *value;
        }
    }

    if data.len() >= PARALLEL_MIN_BYTES {
        data.par_chunks_mut(PARALLEL_CHUNK_BYTES).for_each(serial);
    } else {
        serial(data);
    }
}

use crate::InterpreterWarning;
use crate::color::ColorSpace;
use crate::function::interpolate;
use crate::x_object::image::{ImageKind, ImageXObject};
use hayro_syntax::bit_reader::BitReader;
use hayro_syntax::object::Array;
use hayro_syntax::object::dict::keys::*;
use hayro_syntax::object::stream::{FilterResult, ImageColorSpace, ImageDecodeParams};
use smallvec::SmallVec;
use std::iter;

struct DecodeContext<'a> {
    decoded: FilterResult<'a>,
    width: u32,
    height: u32,
    scale_factors: (f32, f32),
    color_space: ColorSpace,
    bits_per_component: u8,
    decode_arr: SmallVec<[(f32, f32); 4]>,
}

fn decode_context<'a>(
    obj: &ImageXObject<'a>,
    target_dimension: Option<(u32, u32)>,
) -> Option<DecodeContext<'a>> {
    let dict = obj.stream.dict();
    let dict_bpc = dict
        .get::<u8>(BPC)
        .or_else(|| dict.get::<u8>(BITS_PER_COMPONENT));
    let color_space = obj.color_space.clone();
    let is_indexed = obj.color_space.as_ref().is_some_and(|cs| cs.is_indexed());

    let decode_params = ImageDecodeParams {
        is_indexed,
        bpc: dict_bpc,
        num_components: color_space.as_ref().map(|c| c.num_components()),
        target_dimension,
        width: obj.width(),
        height: obj.height(),
    };

    let decoded = obj
        .stream
        .decoded_image(&decode_params)
        .map_err(|_| (obj.warning_sink)(InterpreterWarning::ImageDecodeFailure))
        .ok()?;

    let (mut scale_x, mut scale_y) = (1.0, 1.0);

    let (width, height) = decoded
        .image_data
        .as_ref()
        .map(|d| {
            scale_x = obj.width() as f32 / d.width as f32;
            scale_y = obj.height() as f32 / d.height as f32;

            (d.width, d.height)
        })
        .unwrap_or((obj.width(), obj.height()));

    let color_space = color_space
        .or_else(|| {
            decoded
                .image_data
                .as_ref()
                .map(|i| i.color_space)
                .and_then(|c| {
                    c.and_then(|c| match c {
                        ImageColorSpace::Gray => Some(ColorSpace::device_gray()),
                        ImageColorSpace::Rgb => Some(ColorSpace::device_rgb()),
                        ImageColorSpace::Cmyk => Some(ColorSpace::device_cmyk()),
                        ImageColorSpace::Unknown(_) => None,
                    })
                })
        })
        .unwrap_or(ColorSpace::device_gray());

    let fallback_bpc = if obj.kind == ImageKind::StencilMask {
        1
    } else {
        8
    };

    let bits_per_component = decoded
        .image_data
        .as_ref()
        .map(|i| i.bits_per_component)
        .or(dict_bpc)
        .unwrap_or(fallback_bpc);

    let decode_arr = dict
        .get::<Array<'_>>(D)
        .or_else(|| dict.get::<Array<'_>>(DECODE))
        .map(|a| a.iter::<(f32, f32)>().collect::<SmallVec<_>>())
        .unwrap_or(color_space.default_decode_arr(bits_per_component as f32));

    Some(DecodeContext {
        decoded,
        width,
        height,
        scale_factors: (scale_x, scale_y),
        color_space,
        bits_per_component,
        decode_arr,
    })
}

/// pdfrust: how much a buffer may be padded, or sized from the (untrusted)
/// image dictionary, beyond what the decoded data fills: at most this many
/// elements more than the data itself. A `/Width 4294967295` image whose
/// data inflates to 1 byte was padded to a 4 GiB row (the allocation failed
/// and aborted the process).
pub(super) const DIM_SLACK: usize = 16 << 20;

/// pdfrust: `wanted` elements, but no more than `available` (what the data
/// can fill) plus as much again plus [`DIM_SLACK`]: for capacities and
/// buffers whose size comes from the image dictionary.
pub(super) fn capped_len(wanted: usize, available: usize) -> usize {
    wanted.min(available.saturating_mul(2).saturating_add(DIM_SLACK))
}

#[must_use]
fn fix_image_length<T: Copy>(
    image: &mut Vec<T>,
    width: u32,
    height: &mut u32,
    filler: T,
    num_components: usize,
) -> Option<()> {
    // pdfrust: checked; a row of 0 elements divided by zero below.
    let row_len = (width as usize).checked_mul(num_components)?;
    if row_len == 0 {
        // As before: nothing is kept.
        image.clear();
        return (width != 0 && *height != 0).then_some(());
    }

    match row_len.checked_mul(*height as usize) {
        Some(total) if total <= image.len() => {
            // Too much data (or just the right amount), truncate it.
            image.truncate(total);
        }
        _ => {
            // Too little data, adapt the height and pad.
            *height = u32::try_from(image.len().div_ceil(row_len)).ok()?;

            if !image.len().is_multiple_of(row_len) {
                let pad = row_len - (image.len() % row_len);
                // pdfrust: padding a partial row is fine; padding a few
                // bytes up to a claimed row of gigabytes is refused.
                if pad > image.len().saturating_add(DIM_SLACK) {
                    return None;
                }
                image.extend(iter::repeat_n(filler, pad));
            }
        }
    }

    if width == 0 || *height == 0 {
        None
    } else {
        Some(())
    }
}

fn decode_u8_samples(
    data: &[u8],
    width: u32,
    height: u32,
    color_space: &ColorSpace,
    bits_per_component: u8,
    decode: &[(f32, f32)],
) -> Option<Vec<u8>> {
    let source_max = 2.0_f32.powi(bits_per_component as i32) - 1.0;
    let num_components = color_space.num_components() as usize;
    // pdfrust: a capacity hint only, never beyond the samples in `data`.
    let capacity = capped_len(
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(num_components),
        data.len().saturating_mul(8) / usize::from(bits_per_component.max(1)),
    );
    let ranges = color_space.component_ranges();
    let indexed_hival = color_space.indexed_hival();

    if num_components == 0 {
        return Some(Vec::new());
    }

    let decode_component = |value: u32, component_index: usize| {
        let (decode_min, decode_max) = *decode.get(component_index)?;
        let decoded = interpolate(value as f32, 0.0, source_max, decode_min, decode_max);

        if let Some(hival) = indexed_hival {
            Some((decoded + 0.5).clamp(0.0, hival as f32) as u8)
        } else {
            let (range_min, range_max) = *ranges.get(component_index)?;
            let normalized = if range_min == range_max {
                0.0
            } else {
                (decoded - range_min) / (range_max - range_min)
            };
            Some((normalized * 255.0 + 0.5) as u8)
        }
    };

    match bits_per_component {
        1 | 2 | 4 | 8 => {
            let num_values = 1_usize << bits_per_component;
            let lut = (0..num_components)
                .flat_map(|component| {
                    (0..num_values).map(move |value| decode_component(value as u32, component))
                })
                .collect::<Option<Vec<_>>>()?;

            Some(if bits_per_component == 8 {
                decode_8bit_samples(data, num_components, &lut)
            } else {
                decode_packed_samples(
                    data,
                    width,
                    height,
                    num_components,
                    bits_per_component,
                    &lut,
                )
            })
        }
        1..16 => {
            let mut buf = Vec::with_capacity(capacity);
            for_each_sample(
                data,
                width,
                height,
                num_components,
                bits_per_component,
                |value, index| {
                    buf.push(decode_component(value, index % num_components)?);
                    Some(())
                },
            )?;

            Some(buf)
        }
        16 => Some(
            data.as_chunks::<2>()
                .0
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    decode_component(
                        u16::from_be_bytes([value[0], value[1]]) as u32,
                        index % num_components,
                    )
                })
                .collect::<Option<Vec<_>>>()?,
        ),
        _ => None,
    }
}

pub(super) fn decode_8bit_samples(data: &[u8], num_components: usize, lut: &[u8]) -> Vec<u8> {
    // pdfrust: large buffers are mapped in parallel chunks of whole pixels.
    fn serial(data: &[u8], out: &mut [u8], num_components: usize, lut: &[u8]) {
        if num_components == 1 {
            for (o, value) in out.iter_mut().zip(data) {
                *o = lut[*value as usize];
            }
            return;
        }

        let mut out = out.iter_mut();
        for pixel in data.chunks(num_components) {
            for (component, value) in pixel.iter().enumerate() {
                *out.next().unwrap() = lut[component * 256 + *value as usize];
            }
        }
    }

    if data.len() < PARALLEL_MIN_BYTES {
        let mut buf = vec![0; data.len()];
        serial(data, &mut buf, num_components, lut);
        return buf;
    }

    let mut buf = vec![0; data.len()];
    let chunk = chunk_len(num_components);
    buf.par_chunks_mut(chunk)
        .zip(data.par_chunks(chunk))
        .for_each(|(out, data)| serial(data, out, num_components, lut));

    buf
}

pub(super) fn decode_packed_samples(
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

    // pdfrust: rows past the end of the data (filled from value 0) only up
    // to `capped_len`; `fix_image_length` then lowers the height to the
    // rows produced. Same output unless the dictionary claims far more rows
    // than the data has (1-bit samples: 8 per byte).
    let data_rows = data.len().div_ceil(row_bytes.max(1));
    let height = capped_len(row_samples.saturating_mul(height as usize), row_samples.saturating_mul(data_rows))
        / row_samples;

    if num_components == 1 {
        let mut expanded = [[0_u8; 8]; 256];
        for (byte, samples) in expanded.iter_mut().enumerate() {
            for (i, sample) in samples.iter_mut().take(samples_per_byte).enumerate() {
                let value = (byte >> (8 - bpc * (i + 1))) as u8 & mask;
                *sample = lut[value as usize];
            }
        }

        let mut buf = vec![0; row_samples * height];
        let expand = |(index, out): (usize, &mut [u8])| {
            let row = row_data(index);
            match samples_per_byte {
                8 => expand_row::<8>(row, out, &expanded),
                4 => expand_row::<4>(row, out, &expanded),
                _ => expand_row::<2>(row, out, &expanded),
            }
        };
        // pdfrust: rows are independent; large images are expanded in parallel.
        if buf.len() >= PARALLEL_MIN_BYTES {
            buf.par_chunks_exact_mut(row_samples)
                .enumerate()
                .for_each(expand);
        } else {
            buf.chunks_exact_mut(row_samples).enumerate().for_each(expand);
        }

        return buf;
    }

    // pdfrust: written row by row into a preallocated buffer (in parallel for
    // large images) instead of pushed; same values in the same order.
    let mut buf = vec![0; row_samples * height];
    let unpack = |(index, out): (usize, &mut [u8])| {
        let row = row_data(index);
        let mut component = 0;
        for (sample, out) in out.iter_mut().enumerate() {
            let bit = sample * bpc;
            let byte = row.get(bit / 8).copied().unwrap_or(0);
            let value = (byte >> (8 - bpc - bit % 8)) & mask;
            *out = lut[component * num_values + value as usize];
            component += 1;
            if component == num_components {
                component = 0;
            }
        }
    };
    if buf.len() >= PARALLEL_MIN_BYTES {
        buf.par_chunks_exact_mut(row_samples)
            .enumerate()
            .for_each(unpack);
    } else {
        buf.chunks_exact_mut(row_samples).enumerate().for_each(unpack);
    }

    buf
}

pub(super) fn expand_row<const N: usize>(row: &[u8], out: &mut [u8], expanded: &[[u8; 8]; 256]) {
    let (chunks, remainder) = out.as_chunks_mut::<N>();
    let available = chunks.len().min(row.len());

    for (chunk, byte) in chunks[..available].iter_mut().zip(row) {
        chunk.copy_from_slice(&expanded[*byte as usize][..N]);
    }
    for chunk in &mut chunks[available..] {
        chunk.copy_from_slice(&expanded[0][..N]);
    }

    if !remainder.is_empty() {
        let byte = row.get(chunks.len()).copied().unwrap_or(0);
        remainder.copy_from_slice(&expanded[byte as usize][..remainder.len()]);
    }
}

fn unpack_samples(
    data: &[u8],
    width: u32,
    height: u32,
    num_components: usize,
    bits_per_component: u8,
) -> Option<Vec<u16>> {
    // pdfrust: a capacity hint only, never beyond the samples in `data`.
    let capacity = capped_len(
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(num_components),
        data.len().saturating_mul(8) / usize::from(bits_per_component.max(1)),
    );

    match bits_per_component {
        1..8 | 9..16 => {
            let mut buf = Vec::with_capacity(capacity);
            for_each_sample(
                data,
                width,
                height,
                num_components,
                bits_per_component,
                |value, _| {
                    buf.push(value as u16);
                    Some(())
                },
            )?;

            Some(buf)
        }
        8 => Some(data.iter().map(|value| *value as u16).collect()),
        16 => Some(
            data.as_chunks::<2>()
                .0
                .iter()
                .map(|value| u16::from_be_bytes([value[0], value[1]]))
                .collect(),
        ),
        _ => None,
    }
}

fn for_each_sample(
    data: &[u8],
    width: u32,
    height: u32,
    num_components: usize,
    bits_per_component: u8,
    mut visit: impl FnMut(u32, usize) -> Option<()>,
) -> Option<()> {
    let mut reader = BitReader::new(data);
    let mut index = 0;

    for _ in 0..height {
        for _ in 0..width {
            for _ in 0..num_components {
                // See `stream_ccit_not_enough_data`, some images seemingly don't have
                // enough data, so we just pad with zeroes in this case.
                visit(reader.read(bits_per_component).unwrap_or(0), index)?;
                index += 1;
            }
        }

        reader.align();
    }

    Some(())
}

/// pdfrust: buffers sized from untrusted image dimensions (the fuzz case
/// `open-hayro-fix-image-length-huge-width`: `/Width 4294967295` and 1 byte
/// of data aborted the process allocating a 4 GiB row).
#[cfg(test)]
mod pdfrust_dim_tests {
    use super::{DIM_SLACK, decode_packed_samples, fix_image_length};

    #[test]
    fn huge_claimed_rows_are_not_padded() {
        let mut image = vec![7_u8];
        let mut height = 1;
        assert!(fix_image_length(&mut image, u32::MAX, &mut height, 0, 1).is_none());
        assert_eq!(image.len(), 1);

        // `width * components * height` overflowing `usize` arithmetic.
        let mut image = vec![7_u8; 10];
        let mut height = u32::MAX;
        assert!(fix_image_length(&mut image, u32::MAX, &mut height, 0, 32).is_none());
    }

    #[test]
    fn partial_rows_are_still_padded() {
        // A cut-off last row is padded and the height lowered, as before.
        let mut image = vec![1_u8; 25];
        let mut height = 100;
        assert!(fix_image_length(&mut image, 10, &mut height, 0, 1).is_some());
        assert_eq!((image.len(), height), (30, 3));
        assert_eq!(&image[25..], &[0; 5]);

        // Too much data is cut.
        let mut image = vec![1_u8; 25];
        let mut height = 2;
        assert!(fix_image_length(&mut image, 5, &mut height, 0, 2).is_some());
        assert_eq!((image.len(), height), (20, 2));

        // Zero-sized rows keep nothing.
        let mut image = vec![1_u8; 4];
        let mut height = 2;
        assert!(fix_image_length(&mut image, 0, &mut height, 0, 1).is_none());
        assert!(image.is_empty());
    }

    #[test]
    fn packed_rows_beyond_the_data_are_bounded() {
        let lut: Vec<u8> = (0..2).map(|v| v * 255).collect();
        // 1 byte of 1-bit samples claiming 4294967295 rows of 8 pixels.
        let out = decode_packed_samples(&[0xF0], 8, u32::MAX, 1, 1, &lut);
        assert!(out.len() <= 2 * 8 + DIM_SLACK);
        assert_eq!(&out[..8], &[255, 255, 255, 255, 0, 0, 0, 0]);
        // A short image keeps its claimed rows when the slack covers them.
        let out = decode_packed_samples(&[0xFF], 8, 100, 1, 1, &lut);
        assert_eq!(out.len(), 800);
    }
}