use crate::object::Dict;
use crate::object::dict::keys::COLOR_TRANSFORM;
use crate::object::stream::{FilterResult, ImageColorSpace, ImageData, ImageDecodeParams};
use alloc::borrow::Cow;
use core::num::NonZeroU32;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::colorspace::ColorSpace::CMYK;
use zune_jpeg::zune_core::options::DecoderOptions;

pub(crate) fn decode(
    data: &[u8],
    params: &Dict<'_>,
    image_params: &ImageDecodeParams,
) -> Option<FilterResult<'static>> {
    // pdfrust: the decode itself is shared with `decode_into`.
    let mut decoded = Vec::new();
    let header = decode_into(data, params, image_params, false, |header| {
        decoded = vec![0; header.byte_len()];
        Some((&mut decoded[..], true))
    })?;

    let image_data = ImageData {
        alpha: None,
        color_space: header.color_space,
        bits_per_component: 8,
        width: header.width,
        height: header.height,
    };

    Some(FilterResult {
        data: Cow::Owned(decoded),
        image_data: Some(image_data),
    })
}

/// pdfrust: what a JPEG decodes to (see [`crate::object::Stream::decode_dct_into`]).
#[derive(Debug, Clone, Copy)]
pub struct DctHeader {
    /// The width of the decoded image.
    pub width: u32,
    /// The height of the decoded image.
    pub height: u32,
    /// The number of 8-bit samples per pixel of the decoded image.
    pub components: usize,
    /// The colour space of the decoded samples (`ImageData::color_space` of
    /// [`crate::object::Stream::decoded_image`]).
    pub color_space: Option<ImageColorSpace>,
    /// The samples are YCCK, left for the caller to convert with
    /// [`ycck_to_cmyk`] (only when `keep_ycck` was requested; the decoded
    /// buffer is not final yet when `alloc` is called, so this is already
    /// set then).
    pub ycck: bool,
}

impl DctHeader {
    /// The size of the decoded image in bytes.
    pub fn byte_len(&self) -> usize {
        self.width as usize * self.height as usize * self.components
    }
}

/// Decode a JPEG like [`decode`], but into the buffer `alloc` returns for the
/// header. `alloc` returns the buffer (at least [`DctHeader::byte_len`]
/// bytes; only that prefix is written) and whether it is already zero-filled
/// (upstream decodes into a zeroed `Vec`; a buffer that is not is zeroed
/// first, so the bytes are the same even where the decoder writes nothing:
/// zune-jpeg leaves the rest of the buffer untouched when a scan ends early,
/// for example at a premature EOI). With `keep_ycck`, YCCK samples are not
/// converted to CMYK (see [`DctHeader::ycck`]).
pub(crate) fn decode_into<'b>(
    data: &[u8],
    params: &Dict<'_>,
    image_params: &ImageDecodeParams,
    keep_ycck: bool,
    alloc: impl FnOnce(&DctHeader) -> Option<(&'b mut [u8], bool)>,
) -> Option<DctHeader> {
    decode_into_with(data, params, image_params, keep_ycck, parallel_min_pixels(), alloc)
}

/// pdfrust: images of at least this many pixels are decoded in parallel when
/// their restart markers allow it; `PDFRUST_SERIAL_JPEG=1` turns that off
/// (to compare).
fn parallel_min_pixels() -> usize {
    #[cfg(feature = "std")]
    {
        static SERIAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *SERIAL.get_or_init(|| std::env::var_os("PDFRUST_SERIAL_JPEG").is_some()) {
            return usize::MAX;
        }
        parallel::MIN_PIXELS
    }
    #[cfg(not(feature = "std"))]
    usize::MAX
}

fn decode_into_with<'b>(
    data: &[u8],
    params: &Dict<'_>,
    image_params: &ImageDecodeParams,
    keep_ycck: bool,
    parallel_min_pixels: usize,
    alloc: impl FnOnce(&DctHeader) -> Option<(&'b mut [u8], bool)>,
) -> Option<DctHeader> {
    if image_params.width > u16::MAX as u32 || image_params.height > u16::MAX as u32 {
        return None;
    }

    // Some PDFs have weird JPEGs where the JPEG metadata is completely wrong
    // (for example indicating that one of the dimensions is u16::MAX), but the
    // metadata in the PDF image dictionary is correct. Therefore, we first
    // validate the JPEG metadata and patch the data if any of the dimensions
    // are too large (if they are too small, they will just be padded later on).
    let data = maybe_patch_jpeg_dimensions(data, image_params)?;

    let options = DecoderOptions::default()
        .set_max_width(u16::MAX as usize)
        .set_max_height(u16::MAX as usize);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&*data), options);
    decoder.decode_headers().ok()?;
    let out_colorspace = output_colorspace(&decoder, params, image_params)?;

    decoder.set_options(DecoderOptions::default().jpeg_set_out_colorspace(out_colorspace));
    // Upstream: `decoder.decode()`, which is `decode_headers` (already done),
    // a zeroed `Vec` of `output_buffer_size` bytes and `decode_into` it.
    let size = decoder.output_buffer_size()?;
    let width = decoder.dimensions().unwrap().0 as u32;
    let height = decoder.dimensions().unwrap().1 as u32;
    let header = DctHeader {
        width,
        height,
        components: out_colorspace.num_components(),
        color_space: image_color_space(out_colorspace),
        ycck: keep_ycck && out_colorspace == ColorSpace::YCCK,
    };
    if header.byte_len() != size {
        return None;
    }
    decode_samples(&data, decoder, out_colorspace, header, parallel_min_pixels, alloc)
}

/// pdfrust: the colour space zune-jpeg is asked to decode to (upstream's
/// choice, moved out of `decode_into` so the DC decoder makes the same one).
fn output_colorspace(
    decoder: &zune_jpeg::JpegDecoder<ZCursor<&[u8]>>,
    params: &Dict<'_>,
    image_params: &ImageDecodeParams,
) -> Option<ColorSpace> {
    let color_transform = params.get::<u8>(COLOR_TRANSFORM);
    let input_color_space = decoder.input_colorspace().unwrap();

    let mut out_colorspace = if let Some(num_components) = image_params.num_components
        && !matches!(num_components, 1 | 3 | 4)
    {
        ColorSpace::MultiBand(NonZeroU32::new(num_components as u32)?)
    } else {
        match input_color_space {
            ColorSpace::YCbCr => {
                if color_transform.is_none_or(|c| c == 1) {
                    ColorSpace::RGB
                } else {
                    ColorSpace::YCbCr
                }
            }
            ColorSpace::RGB | ColorSpace::RGBA => ColorSpace::RGB,
            ColorSpace::Luma | ColorSpace::LumaA => ColorSpace::Luma,
            // TODO: Find test case with color transform on cmyk
            CMYK => CMYK,
            ColorSpace::YCCK => ColorSpace::YCCK,
            _ => ColorSpace::RGB,
        }
    };

    // In case image had APP14 marker, we might have to override the colorspace.
    if input_color_space == CMYK && decoder.info().unwrap().components == 3 {
        out_colorspace = ColorSpace::RGB;
    }
    Some(out_colorspace)
}

/// pdfrust: `ImageData::color_space` of samples in `out_colorspace`.
fn image_color_space(out_colorspace: ColorSpace) -> Option<ImageColorSpace> {
    match out_colorspace {
        ColorSpace::RGB | ColorSpace::YCbCr => Some(ImageColorSpace::Rgb),
        ColorSpace::Luma => Some(ImageColorSpace::Gray),
        ColorSpace::YCCK | CMYK => Some(ImageColorSpace::Cmyk),
        ColorSpace::MultiBand(_) => None,
        _ => None,
    }
}

/// pdfrust: whether `jpeg_len` bytes of JPEG can decode to `output_len`
/// bytes. The frame header alone sets the output size (up to 65535 x 65535
/// x 4 bytes), and the buffer is allocated before any entropy-coded data is
/// read. Every 8x8 block of every component takes at least one bit in a
/// scan (its DC code; an end-of-band run can cover many blocks' AC data),
/// so even with 4:2:0 subsampling and 3 output bytes per pixel a valid
/// JPEG decodes to well under 4096 output bytes per input byte. Small
/// outputs are always allowed, so a damaged or cut-off JPEG still decodes
/// as before unless it is both tiny and claims a huge image.
pub(crate) fn plausible_jpeg_output(jpeg_len: usize, output_len: usize) -> bool {
    output_len <= crate::filter::MAX_DECODED_LEN
        && output_len <= jpeg_len.saturating_mul(4096).saturating_add(16 << 20)
}

/// The rest of `decode_into_with`: decode into the buffer `alloc` returns.
fn decode_samples<'b>(
    data: &[u8],
    mut decoder: zune_jpeg::JpegDecoder<ZCursor<&[u8]>>,
    out_colorspace: ColorSpace,
    header: DctHeader,
    parallel_min_pixels: usize,
    alloc: impl FnOnce(&DctHeader) -> Option<(&'b mut [u8], bool)>,
) -> Option<DctHeader> {
    let size = header.byte_len();
    if !plausible_jpeg_output(data.len(), size) {
        return None;
    }
    let (out, zeroed) = alloc(&header)?;
    let out = out.get_mut(..size)?;

    // pdfrust: a JPEG whose restart intervals are whole rows of MCUs is cut
    // into independent JPEGs that are decoded in parallel (see `parallel`).
    let pixels = header.width as usize * header.height as usize;
    #[cfg(feature = "std")]
    let done = if pixels >= parallel_min_pixels {
        parallel::decode(&data, out_colorspace, &header, out, zeroed)
    } else {
        Outcome::NotApplicable
    };
    #[cfg(not(feature = "std"))]
    let done = {
        let _ = (pixels, parallel_min_pixels);
        Outcome::NotApplicable
    };
    match done {
        Outcome::Decoded => {
            #[cfg(test)]
            pdfrust_tests::PARALLEL_DECODES.with(|n| n.set(n.get() + 1));
        }
        outcome => {
            // A failed parallel attempt may have written parts of the buffer.
            if !zeroed || matches!(outcome, Outcome::Failed) {
                zero(out);
            }
            decoder.decode_into(out).ok()?;
        }
    }

    if out_colorspace == ColorSpace::YCCK && !header.ycck {
        ycck_to_cmyk(out);
    }

    Some(header)
}

/// pdfrust: what the parallel decode did.
#[cfg_attr(not(feature = "std"), allow(dead_code))]
enum Outcome {
    /// The image does not qualify; the buffer is untouched.
    NotApplicable,
    /// A chunk failed; the buffer may have been written.
    Failed,
    Decoded,
}

/// pdfrust: parallel decoding of JPEGs with restart markers.
///
/// A restart marker (RSTn) resets the entropy decoder and the DC predictors,
/// so the entropy-coded data between two markers (a restart interval) can be
/// decoded on its own. When every interval is a whole number of MCU rows and
/// no component is subsampled (so no output row depends on rows of another
/// interval: no upsampling), a run of intervals is a complete baseline JPEG
/// of its own once it is given the original header segments with the frame
/// height set to its row count and an EOI. Each such chunk is decoded by
/// zune-jpeg, with the same options as the whole image, straight into its
/// rows of the output buffer, all chunks in parallel. The decoder and the
/// per-block and per-pixel work are the same, so the samples are the same
/// (checked against the serial decode on generated JPEGs and real print
/// files).
///
/// Only taken for a frame zune-jpeg decodes with one interleaved scan:
/// SOF0/SOF1 (Huffman, 8-bit), one SOS with all components, no other
/// marker in the entropy-coded data than RST0-7 before the EOI, the expected
/// number of restart markers, and at least [`MIN_PIXELS`] pixels. The chunks
/// run in strict mode: anything zune-jpeg would otherwise paper over
/// (premature end of data, a corrupt block, a stray marker) fails the chunk,
/// and then the whole image is decoded serially, as before.
#[cfg(feature = "std")]
mod parallel {
    use super::{DctHeader, Outcome};
    use alloc::vec::Vec;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    /// Smaller images are decoded serially (a few milliseconds).
    pub(super) const MIN_PIXELS: usize = 4_000_000;

    /// Where the parts of the JPEG are.
    #[derive(Debug, PartialEq)]
    pub(super) struct Layout {
        /// Offset of the frame height in the SOF segment.
        pub(super) height_at: usize,
        /// End of the SOS segment: the entropy-coded data starts here.
        pub(super) scan_start: usize,
        pub(super) width: usize,
        pub(super) height: usize,
        /// Restart interval in MCUs.
        pub(super) interval: usize,
        /// Offsets of the RSTn markers of the scan (before the EOI).
        pub(super) restarts: Vec<usize>,
        /// Offset of the EOI marker.
        pub(super) eoi: usize,
    }

    fn be16(data: &[u8], at: usize) -> Option<usize> {
        Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]) as usize)
    }

    /// The layout of a JPEG that qualifies (see the module comment), else
    /// `None`.
    pub(super) fn layout(data: &[u8]) -> Option<Layout> {
        if data.get(..2)? != [0xFF, 0xD8] {
            return None;
        }
        let mut i = 2;
        let mut frame: Option<(usize, usize, usize, usize)> = None;
        let mut interval = 0;
        let scan_start = loop {
            if *data.get(i)? != 0xFF {
                return None;
            }
            // Fill bytes before a marker.
            while *data.get(i + 1)? == 0xFF {
                i += 1;
            }
            let marker = *data.get(i + 1)?;
            let len = be16(data, i + 2)?;
            if len < 2 {
                return None;
            }
            let next = i + 2 + len;
            match marker {
                // Baseline and extended sequential Huffman frames.
                0xC0 | 0xC1 => {
                    if frame.is_some() || *data.get(i + 4)? != 8 {
                        return None;
                    }
                    let height = be16(data, i + 5)?;
                    let width = be16(data, i + 7)?;
                    let components = *data.get(i + 9)? as usize;
                    if !matches!(components, 1 | 3 | 4) || len != 8 + 3 * components {
                        return None;
                    }
                    // No subsampling: every component 1x1.
                    for c in 0..components {
                        if *data.get(i + 11 + 3 * c)? != 0x11 {
                            return None;
                        }
                    }
                    frame = Some((i + 5, width, height, components));
                }
                // DHT, DQT, APPn, COM.
                0xC4 | 0xDB | 0xE0..=0xEF | 0xFE => {}
                // DRI.
                0xDD => interval = be16(data, i + 4)?,
                // SOS: one scan with all components.
                0xDA => {
                    let (_, _, _, components) = frame?;
                    if *data.get(i + 4)? as usize != components {
                        return None;
                    }
                    break next;
                }
                // Anything else (other frame types, arithmetic coding, DNL,
                // a second SOI, ...): not handled here.
                _ => return None,
            }
            i = next;
        };
        let (height_at, width, height, _) = frame?;
        if interval == 0 || width == 0 || height == 0 || scan_start > data.len() {
            return None;
        }

        // Markers of the entropy-coded data: every 0xFF not followed by a
        // stuffed 0x00. Checked per position, so the search runs in
        // parallel over pieces of the data.
        let scan = &data[scan_start..];
        let find = |piece: usize, len: usize| -> Vec<usize> {
            let mut found = Vec::new();
            let end = (piece + len).min(scan.len());
            let mut k = piece;
            while k < end {
                match scan[k..end].iter().position(|&b| b == 0xFF) {
                    Some(p) => {
                        k += p;
                        if scan.get(k + 1).is_some_and(|&b| b != 0) {
                            found.push(scan_start + k);
                        }
                        k += 1;
                    }
                    None => break,
                }
            }
            found
        };
        const PIECE: usize = 1 << 20;
        let markers: Vec<usize> = {
            use rayon::prelude::*;
            (0..scan.len().div_ceil(PIECE))
                .into_par_iter()
                .flat_map_iter(|p| find(p * PIECE, PIECE))
                .collect()
        };
        let mut restarts = Vec::new();
        let mut eoi = None;
        for m in markers {
            match data[m + 1] {
                0xD0..=0xD7 => restarts.push(m),
                0xD9 => {
                    eoi = Some(m);
                    break;
                }
                // Fill bytes or another marker inside the scan.
                _ => return None,
            }
        }
        Some(Layout { height_at, scan_start, width, height, interval, restarts, eoi: eoi? })
    }

    /// The rows of each chunk and the byte range of its intervals.
    pub(super) struct Chunk {
        pub(super) rows: core::ops::Range<usize>,
        pub(super) data: core::ops::Range<usize>,
    }

    /// Cut `layout` into at most `max_chunks` runs of whole restart
    /// intervals; `None` if the intervals are not whole MCU rows or the
    /// number of restart markers does not match the image size.
    pub(super) fn chunks(l: &Layout, max_chunks: usize) -> Option<Vec<Chunk>> {
        let mcus_per_row = l.width.div_ceil(8);
        if l.interval % mcus_per_row != 0 {
            return None;
        }
        let rows_per_interval = l.interval / mcus_per_row * 8;
        let intervals = l.height.div_ceil(rows_per_interval);
        if l.restarts.len() + 1 != intervals || intervals < 2 {
            return None;
        }
        let start = |i: usize| if i == 0 { l.scan_start } else { l.restarts[i - 1] + 2 };
        let end = |i: usize| if i + 1 == intervals { l.eoi } else { l.restarts[i] };
        let n = max_chunks.clamp(1, intervals);
        Some(
            (0..n)
                .map(|c| {
                    let (a, b) = (c * intervals / n, (c + 1) * intervals / n);
                    Chunk {
                        rows: a * rows_per_interval..(b * rows_per_interval).min(l.height),
                        data: start(a)..end(b - 1),
                    }
                })
                .collect(),
        )
    }

    /// A complete JPEG of the rows of `chunk`.
    pub(super) fn chunk_jpeg(data: &[u8], l: &Layout, chunk: &Chunk) -> Vec<u8> {
        let mut jpeg = Vec::with_capacity(l.scan_start + chunk.data.len() + 2);
        jpeg.extend_from_slice(&data[..l.scan_start]);
        let rows = (chunk.rows.end - chunk.rows.start) as u16;
        jpeg[l.height_at..l.height_at + 2].copy_from_slice(&rows.to_be_bytes());
        jpeg.extend_from_slice(&data[chunk.data.clone()]);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    /// Decode one chunk into `out` (its rows), with the options of the
    /// whole image and strict error handling.
    pub(super) fn decode_chunk(jpeg: &[u8], out_colorspace: ColorSpace, width: usize, rows: usize, out: &mut [u8]) -> bool {
        let options = DecoderOptions::default()
            .set_max_width(u16::MAX as usize)
            .set_max_height(u16::MAX as usize)
            .set_strict_mode(true);
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
        if decoder.decode_headers().is_err() {
            return false;
        }
        // As in `decode_into` (which replaces the options the same way).
        decoder.set_options(
            DecoderOptions::default()
                .jpeg_set_out_colorspace(out_colorspace)
                .set_strict_mode(true),
        );
        if decoder.dimensions() != Some((width, rows)) || decoder.output_buffer_size() != Some(out.len()) {
            return false;
        }
        decoder.decode_into(out).is_ok()
    }

    pub(super) fn decode(
        data: &[u8],
        out_colorspace: ColorSpace,
        header: &DctHeader,
        out: &mut [u8],
        zeroed: bool,
    ) -> Outcome {
        use rayon::prelude::*;

        let Some(layout) = layout(data) else { return Outcome::NotApplicable };
        if (layout.width, layout.height) != (header.width as usize, header.height as usize) {
            return Outcome::NotApplicable;
        }
        // A few chunks per thread, so threads that finish early (or are busy
        // with other work) do not leave the rest waiting.
        let Some(chunks) = chunks(&layout, rayon::current_num_threads() * 4) else {
            return Outcome::NotApplicable;
        };
        let row_bytes = header.width as usize * header.components;
        // Split the output into the chunks' rows.
        let mut slices = Vec::with_capacity(chunks.len());
        let mut rest = &mut out[..];
        for c in &chunks {
            let (head, tail) = rest.split_at_mut((c.rows.end - c.rows.start) * row_bytes);
            slices.push(head);
            rest = tail;
        }
        let ok = chunks.par_iter().zip(slices.into_par_iter()).all(|(c, slice)| {
            if !zeroed {
                slice.fill(0);
            }
            let jpeg = chunk_jpeg(data, &layout, c);
            decode_chunk(&jpeg, out_colorspace, header.width as usize, c.rows.end - c.rows.start, slice)
        });
        if ok { Outcome::Decoded } else { Outcome::Failed }
    }
}

fn zero(data: &mut [u8]) {
    #[cfg(feature = "std")]
    if data.len() >= PARALLEL_MIN_BYTES {
        use rayon::prelude::*;

        data.par_chunks_mut(PARALLEL_CHUNK_BYTES)
            .for_each(|c| c.fill(0));
        return;
    }

    data.fill(0);
}

/// pdfrust: buffers of at least this many bytes are converted in parallel
/// chunks (see README.pdfrust.md). The conversion is per pixel, so the result
/// does not depend on the chunking.
#[cfg(feature = "std")]
const PARALLEL_MIN_BYTES: usize = 1 << 20;
#[cfg(feature = "std")]
const PARALLEL_CHUNK_BYTES: usize = 1 << 18;

/// pdfrust: convert decoded YCCK samples (4 per pixel) to CMYK in place (K
/// is kept), exactly as `decoded_image` does for a YCCK JPEG. Per pixel, so
/// it may be applied to any run of whole pixels (see
/// [`crate::object::Stream::decode_dct_into`]).
pub fn ycck_to_cmyk(data: &mut [u8]) {
    #[cfg(feature = "std")]
    if data.len() >= PARALLEL_MIN_BYTES {
        use rayon::prelude::*;

        // The chunk length is a multiple of 4, so every chunk starts on a pixel.
        data.par_chunks_mut(PARALLEL_CHUNK_BYTES)
            .for_each(ycck_to_cmyk_serial);
        return;
    }

    ycck_to_cmyk_serial(data);
}

fn ycck_to_cmyk_serial(data: &mut [u8]) {
    let (pixels, rest) = data.as_chunks_mut::<4>();
    for c in pixels {
        ycck_pixel(c);
    }
    // Same as upstream for a trailing partial pixel (never happens for a
    // decoded JPEG, whose size is width * height * 4).
    for c in rest.chunks_mut(4) {
        ycck_pixel(c);
    }
}

// See <https://github.com/mozilla/pdf.js/blob/69595a29192b7704733404a42a2ebb537601117b/src/core/jpg.js#L1331>
#[inline(always)]
fn ycck_pixel(c: &mut [u8]) {
    let y = c[0] as f32;
    let cb = c[1] as f32;
    let cr = c[2] as f32;
    c[0] = (434.456 - y - 1.402 * cr) as u8;
    c[1] = (119.541 - y + 0.344 * cb + 0.714 * cr) as u8;
    c[2] = (481.816 - y - 1.772 * cb) as u8;
}

fn maybe_patch_jpeg_dimensions<'a>(
    data: &'a [u8],
    image_params: &ImageDecodeParams,
) -> Option<Cow<'a, [u8]>> {
    let sof_offset = find_sof_marker(data)?;

    let height_offset = sof_offset.checked_add(5)?;
    let width_offset = sof_offset.checked_add(7)?;

    let jpeg_height = u16::from_be_bytes([
        *data.get(height_offset)?,
        *data.get(height_offset.checked_add(1)?)?,
    ]);
    let jpeg_width = u16::from_be_bytes([
        *data.get(width_offset)?,
        *data.get(width_offset.checked_add(1)?)?,
    ]);

    let jpeg_area = (jpeg_width as usize).checked_mul(jpeg_height as usize)?;
    let image_area = (image_params.width as usize).checked_mul(image_params.height as usize)?;
    let need_patch = jpeg_area > image_area;

    if !need_patch {
        return Some(Cow::Borrowed(data));
    }

    let target_w = (image_params.width as u16).to_be_bytes();
    let target_h = (image_params.height as u16).to_be_bytes();

    let mut patched = data.to_vec();
    patched[height_offset..height_offset.checked_add(2)?].copy_from_slice(&target_h);
    patched[width_offset..width_offset.checked_add(2)?].copy_from_slice(&target_w);

    Some(Cow::Owned(patched))
}

fn find_sof_marker(data: &[u8]) -> Option<usize> {
    let mut i = 0_usize;

    while i.checked_add(1).is_some_and(|next| next < data.len()) {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }

        let marker = data[i + 1];

        // Note: Not sure if 100% correct/robust, is AI-generated.
        match marker {
            // All SOF markers carry dimensions: SOF0–SOF15, excluding
            // 0xC4 (DHT), 0xC8 (JPG), 0xCC (DAC) which are not frame markers.
            0xC0..=0xCF if marker != 0xC4 && marker != 0xC8 && marker != 0xCC => {
                return Some(i);
            }
            // Skip padding bytes (0xFF followed by 0xFF).
            0xFF => {
                i += 1;

                continue;
            }
            // SOI (0xD8), EOI (0xD9), TEM (0x01) and stuffed byte (0x00)
            // are standalone markers with no payload.
            0xD8 | 0xD9 | 0x01 | 0x00 => {
                i += 2;

                continue;
            }
            // All other markers have a 2-byte length field — skip over them.
            _ => {
                let len_start = i.checked_add(2)?;
                let len_end = i.checked_add(3)?;
                let seg_len =
                    u16::from_be_bytes([*data.get(len_start)?, *data.get(len_end)?]) as usize;

                i = i.checked_add(2)?.checked_add(seg_len)?;
            }
        }
    }

    None
}

/// pdfrust: decode a JPEG at 1/8 of its size from its DC coefficients only
/// (see [`crate::object::Stream::decode_dct_dc_into`]). The header has the
/// reduced size `ceil(w / 8) x ceil(h / 8)`; the samples are in the layout
/// and colour space the full decode returns (`decode_into`), including the
/// YCCK conversion unless `keep_ycck`.
pub(crate) fn decode_dc_into<'b>(
    data: &[u8],
    params: &Dict<'_>,
    image_params: &ImageDecodeParams,
    keep_ycck: bool,
    alloc: impl FnOnce(&DctHeader) -> Option<(&'b mut [u8], bool)>,
) -> Option<DctHeader> {
    if image_params.width > u16::MAX as u32 || image_params.height > u16::MAX as u32 {
        return None;
    }
    let data = maybe_patch_jpeg_dimensions(data, image_params)?;
    let options = DecoderOptions::default()
        .set_max_width(u16::MAX as usize)
        .set_max_height(u16::MAX as usize);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&*data), options);
    decoder.decode_headers().ok()?;
    let out_colorspace = output_colorspace(&decoder, params, image_params)?;
    let input = decoder.input_colorspace()?;
    let (w, h) = decoder.dimensions()?;
    let frame = dc::Frame::parse(&data)?;
    let n = out_colorspace.num_components();
    if (frame.width, frame.height) != (w, h) || frame.components.len() != n {
        return None;
    }
    // The samples are what zune-jpeg produces before its colour conversion;
    // the only conversion it does on these (raw) layouts is YCbCr to RGB.
    let ycbcr_to_rgb = match (input, out_colorspace) {
        (ColorSpace::YCbCr, ColorSpace::RGB) => true,
        (a, b) if a == b => false,
        _ => return None,
    };
    if input == CMYK && n == 3 {
        return None;
    }
    let header = DctHeader {
        width: w.div_ceil(8) as u32,
        height: h.div_ceil(8) as u32,
        components: n,
        color_space: image_color_space(out_colorspace),
        ycck: keep_ycck && out_colorspace == ColorSpace::YCCK,
    };
    // pdfrust: one sample per block, so the full-size bound covers it.
    if !plausible_jpeg_output(data.len(), header.byte_len()) {
        return None;
    }
    let (out, _zeroed) = alloc(&header)?;
    // Every sample is written.
    let out = out.get_mut(..header.byte_len())?;
    if !frame.decode(&data, out) {
        return None;
    }
    if ycbcr_to_rgb {
        for px in out.as_chunks_mut::<3>().0 {
            *px = dc::ycbcr_to_rgb(*px);
        }
    }
    if out_colorspace == ColorSpace::YCCK && !header.ycck {
        ycck_to_cmyk(out);
    }
    Some(header)
}

/// pdfrust: a baseline Huffman entropy decoder that keeps only the DC
/// coefficients (the AC symbols are read and skipped, no IDCT): one sample
/// per 8x8 block, the value zune-jpeg's IDCT gives a block without AC
/// coefficients (`(dc * q + 1028) >> 3`, clamped), i.e. the block's mean.
/// Only SOF0/SOF1 frames of 8-bit samples, every component 1x1, one scan
/// with all components; restart intervals are decoded in parallel.
mod dc {
    use alloc::vec::Vec;

    /// A Huffman table: a 9-bit lookahead table and the canonical decoding
    /// tables for longer codes.
    struct Huffman {
        /// `len << 8 | symbol` for codes of up to `FAST_BITS` bits, else 0.
        fast: Vec<u16>,
        /// For AC tables, how to step over a coefficient whose code and
        /// extra bits fit in `FAST_BITS` (see [`SKIP_EOB`]), else 0.
        skip: Vec<u16>,
        maxcode: [i32; 18],
        valptr: [i32; 17],
        mincode: [i32; 17],
        values: Vec<u8>,
    }

    const FAST_BITS: u32 = 11;

    impl Huffman {
        fn new(counts: &[u8; 16], values: &[u8]) -> Option<Self> {
            let mut fast = alloc::vec![0u16; 1 << FAST_BITS];
            let (mut maxcode, mut valptr, mut mincode) = ([-1i32; 18], [0i32; 17], [0i32; 17]);
            let mut code = 0i32;
            let mut k = 0usize;
            for len in 1..=16usize {
                let n = counts[len - 1] as usize;
                valptr[len] = k as i32;
                mincode[len] = code;
                for _ in 0..n {
                    if k >= values.len() || code >= (1 << len) {
                        return None;
                    }
                    if len as u32 <= FAST_BITS {
                        let shift = FAST_BITS - len as u32;
                        let first = (code as usize) << shift;
                        for e in &mut fast[first..first + (1 << shift)] {
                            *e = ((len as u16) << 8) | values[k] as u16;
                        }
                    }
                    code += 1;
                    k += 1;
                }
                maxcode[len] = if n > 0 { code - 1 } else { -1 };
                code <<= 1;
            }
            maxcode[17] = i32::MAX;
            let skip = fast
                .iter()
                .map(|&e| {
                    if e == 0 {
                        return 0;
                    }
                    let (len, rs) = ((e >> 8) as u32, e as u8);
                    let (r, s) = ((rs >> 4) as u32, (rs & 15) as u32);
                    match (r, s) {
                        // End of block.
                        (0, 0) => SKIP_EOB | len as u16,
                        // 16 zeros.
                        (15, 0) => (16 << 5) | len as u16,
                        (_, 0) => SKIP_EOB | len as u16,
                        _ if len + s <= FAST_BITS => (((r + 1) << 5) | (len + s)) as u16,
                        _ => 0,
                    }
                })
                .collect();
            Some(Self { fast, skip, maxcode, valptr, mincode, values: values.to_vec() })
        }
    }

    /// A [`Huffman::skip`] entry: bits 0-4 the bits to consume (code plus
    /// extra bits), bits 5-9 the coefficient positions to advance, or
    /// `SKIP_EOB` for the end of the block.
    const SKIP_EOB: u16 = 0x8000;

    /// Bits of the entropy-coded data `data[pos..end]`, with byte stuffing
    /// removed; a marker (or the end) reads as zero bits, as in zune-jpeg.
    struct Bits<'a> {
        data: &'a [u8],
        pos: usize,
        end: usize,
        buf: u64,
        count: u32,
    }

    impl<'a> Bits<'a> {
        fn new(data: &'a [u8], pos: usize, end: usize) -> Self {
            Self { data, pos, end: end.min(data.len()), buf: 0, count: 0 }
        }

        #[inline(always)]
        fn fill(&mut self) {
            // Fast path: the next 8 bytes hold no 0xFF (no stuffing, no
            // marker), so the whole bytes that fit go in at once.
            if self.count <= 56 && self.pos + 8 <= self.end {
                let w = u64::from_be_bytes(self.data[self.pos..self.pos + 8].try_into().unwrap());
                let x = !w;
                if x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080 == 0 {
                    let n = (64 - self.count) / 8;
                    let add = if n == 8 { w } else { (w >> (64 - 8 * n)) << (64 - 8 * n) };
                    self.buf |= add >> self.count;
                    self.count += 8 * n;
                    self.pos += n as usize;
                    return;
                }
            }
            while self.count <= 56 {
                let mut byte = 0u8;
                if self.pos < self.end {
                    let b = self.data[self.pos];
                    if b != 0xFF {
                        byte = b;
                        self.pos += 1;
                    } else if self.data.get(self.pos + 1) == Some(&0) {
                        byte = 0xFF;
                        self.pos += 2;
                    }
                    // Else a marker: stay before it, read zeros.
                }
                self.buf |= (byte as u64) << (56 - self.count);
                self.count += 8;
            }
        }

        #[inline(always)]
        fn peek(&self, n: u32) -> u32 {
            (self.buf >> (64 - n)) as u32
        }

        #[inline(always)]
        fn consume(&mut self, n: u32) {
            self.buf <<= n;
            self.count -= n;
        }

        #[inline(always)]
        fn bits(&mut self, n: u32) -> u32 {
            if n == 0 {
                return 0;
            }
            if self.count < n {
                self.fill();
            }
            let v = self.peek(n);
            self.consume(n);
            v
        }

        #[inline(always)]
        fn symbol(&mut self, t: &Huffman) -> Option<u8> {
            if self.count < 16 {
                self.fill();
            }
            let e = t.fast[self.peek(FAST_BITS) as usize];
            if e != 0 {
                self.consume((e >> 8) as u32);
                return Some(e as u8);
            }
            let code16 = self.peek(16) as i32;
            for len in FAST_BITS as usize + 1..=16 {
                let code = code16 >> (16 - len);
                if code <= t.maxcode[len] {
                    self.consume(len as u32);
                    return t.values.get((t.valptr[len] + code - t.mincode[len]) as usize).copied();
                }
            }
            None
        }

        /// Skip to just after the next RSTn marker and start afresh.
        fn restart(&mut self) {
            self.buf = 0;
            self.count = 0;
            while self.pos + 1 < self.end {
                if self.data[self.pos] == 0xFF && (0xD0..=0xD7).contains(&self.data[self.pos + 1]) {
                    self.pos += 2;
                    return;
                }
                self.pos += 1;
            }
        }
    }

    #[inline(always)]
    fn extend(v: u32, s: u32) -> i32 {
        if s == 0 {
            0
        } else if v < 1 << (s - 1) {
            v as i32 - (1 << s) + 1
        } else {
            v as i32
        }
    }

    pub(super) struct Component {
        id: u8,
        /// DC quantization value of its table.
        q0: i32,
        dc: usize,
        ac: usize,
    }

    pub(super) struct Frame {
        pub(super) width: usize,
        pub(super) height: usize,
        pub(super) components: Vec<Component>,
        /// Frame indices of the scan's components, in scan order.
        scan: Vec<usize>,
        tables: Vec<Option<Huffman>>,
        interval: usize,
        scan_start: usize,
    }

    fn be16(data: &[u8], at: usize) -> Option<usize> {
        Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]) as usize)
    }

    impl Frame {
        /// The frame and scan of `data` if it is a JPEG this decoder handles.
        pub(super) fn parse(data: &[u8]) -> Option<Self> {
            if data.get(..2)? != [0xFF, 0xD8] {
                return None;
            }
            let mut qt = [[0i32; 1]; 4];
            let mut q_seen = [false; 4];
            // DC tables 0-3, then AC tables 0-3.
            let mut tables: Vec<Option<Huffman>> = (0..8).map(|_| None).collect();
            let mut frame: Option<(usize, usize, Vec<(u8, usize)>)> = None;
            let mut interval = 0;
            let mut i = 2;
            loop {
                if *data.get(i)? != 0xFF {
                    return None;
                }
                while *data.get(i + 1)? == 0xFF {
                    i += 1;
                }
                let marker = *data.get(i + 1)?;
                let len = be16(data, i + 2)?;
                if len < 2 {
                    return None;
                }
                let seg = data.get(i + 4..i + 2 + len)?;
                match marker {
                    0xC0 | 0xC1 => {
                        if frame.is_some() || *seg.first()? != 8 {
                            return None;
                        }
                        let height = be16(seg, 1)?;
                        let width = be16(seg, 3)?;
                        let n = *seg.get(5)? as usize;
                        if n == 0 || n > 4 || seg.len() != 6 + 3 * n {
                            return None;
                        }
                        let mut comps = Vec::with_capacity(n);
                        for c in 0..n {
                            if seg[7 + 3 * c] != 0x11 {
                                return None;
                            }
                            comps.push((seg[6 + 3 * c], (seg[8 + 3 * c] & 3) as usize));
                        }
                        frame = Some((width, height, comps));
                    }
                    0xC4 => {
                        let mut p = 0;
                        while p < seg.len() {
                            let tc_th = seg[p];
                            let (class, id) = ((tc_th >> 4) as usize, (tc_th & 15) as usize);
                            if class > 1 || id > 3 {
                                return None;
                            }
                            let counts: [u8; 16] = seg.get(p + 1..p + 17)?.try_into().ok()?;
                            let total: usize = counts.iter().map(|&c| c as usize).sum();
                            let values = seg.get(p + 17..p + 17 + total)?;
                            tables[class * 4 + id] = Some(Huffman::new(&counts, values)?);
                            p += 17 + total;
                        }
                    }
                    0xDB => {
                        let mut p = 0;
                        while p < seg.len() {
                            let (pq, tq) = ((seg[p] >> 4) as usize, (seg[p] & 15) as usize);
                            if tq > 3 || pq > 1 {
                                return None;
                            }
                            // Only the DC value (the first, in zigzag order) is needed.
                            qt[tq][0] = if pq == 0 { *seg.get(p + 1)? as i32 } else { be16(seg, p + 1)? as i32 };
                            q_seen[tq] = true;
                            p += 1 + 64 * (pq + 1);
                        }
                    }
                    0xDD => interval = be16(seg, 0)?,
                    0xE0..=0xEF | 0xFE => {}
                    0xDA => {
                        let (width, height, comps) = frame?;
                        let ns = *seg.first()? as usize;
                        if ns != comps.len() || seg.len() != 4 + 2 * ns {
                            return None;
                        }
                        let (ss, se, a) = (seg[1 + 2 * ns], seg[2 + 2 * ns], seg[3 + 2 * ns]);
                        if ss != 0 || se != 63 || a != 0 || width == 0 || height == 0 {
                            return None;
                        }
                        let mut components = Vec::with_capacity(ns);
                        for &(id, tq) in &comps {
                            if !q_seen[tq] {
                                return None;
                            }
                            components.push(Component { id, q0: qt[tq][0], dc: 0, ac: 4 });
                        }
                        let mut scan = Vec::with_capacity(ns);
                        for s in 0..ns {
                            let (id, t) = (seg[1 + 2 * s], seg[2 + 2 * s]);
                            let f = components.iter().position(|c| c.id == id)?;
                            if scan.contains(&f) {
                                return None;
                            }
                            let (td, ta) = ((t >> 4) as usize, (t & 15) as usize);
                            if td > 3 || ta > 3 || tables[td].is_none() || tables[4 + ta].is_none() {
                                return None;
                            }
                            components[f].dc = td;
                            components[f].ac = 4 + ta;
                            scan.push(f);
                        }
                        return Some(Self { width, height, components, scan, tables, interval, scan_start: i + 2 + len });
                    }
                    _ => return None,
                }
                i += 2 + len;
            }
        }

        fn mcus(&self) -> (usize, usize) {
            (self.width.div_ceil(8), self.height.div_ceil(8))
        }

        /// Decode MCUs `first..first + count` (raster order) from the data
        /// starting at `pos` (an interval start) into `out` (their samples).
        fn decode_range(&self, data: &[u8], pos: usize, end: usize, first: usize, count: usize, out: &mut [u8]) -> bool {
            let n = self.components.len();
            let mut bits = Bits::new(data, pos, end);
            let mut pred = [0i32; 4];
            for m in 0..count {
                if self.interval > 0 && m > 0 && (first + m) % self.interval == 0 {
                    bits.restart();
                    pred = [0; 4];
                }
                for &f in &self.scan {
                    let c = &self.components[f];
                    let (Some(dc), Some(ac)) = (&self.tables[c.dc], &self.tables[c.ac]) else { return false };
                    let Some(s) = bits.symbol(dc) else { return false };
                    if s > 15 {
                        return false;
                    }
                    let v = bits.bits(s as u32);
                    pred[f] += extend(v, s as u32);
                    let sample = ((pred[f] * c.q0 + 1028) >> 3).clamp(0, 255) as u8;
                    out[m * n + f] = sample;
                    // Skip the AC coefficients.
                    let mut k = 1;
                    while k < 64 {
                        if bits.count < 16 {
                            bits.fill();
                        }
                        let e = ac.skip[bits.peek(FAST_BITS) as usize];
                        if e != 0 {
                            bits.consume((e & 31) as u32);
                            if e & SKIP_EOB != 0 {
                                break;
                            }
                            k += ((e >> 5) & 31) as usize;
                            continue;
                        }
                        let Some(rs) = bits.symbol(ac) else { return false };
                        let (r, s) = ((rs >> 4) as u32, (rs & 15) as u32);
                        if s == 0 {
                            if r != 15 {
                                break;
                            }
                            k += 16;
                            continue;
                        }
                        k += r as usize + 1;
                        if bits.count < s {
                            bits.fill();
                        }
                        bits.consume(s);
                    }
                }
            }
            true
        }

        /// Decode the whole image into `out` (`ceil(w/8) * ceil(h/8)` pixels
        /// of `components` samples): in parallel over runs of restart
        /// intervals when the scan has them, else in one pass.
        pub(super) fn decode(&self, data: &[u8], out: &mut [u8]) -> bool {
            let n = self.components.len();
            let (mw, mh) = self.mcus();
            let total = mw * mh;
            if out.len() != total * n {
                return false;
            }
            #[cfg(feature = "std")]
            if self.interval > 0 {
                if let Some(l) = super::parallel::layout(data) {
                    let intervals = total.div_ceil(self.interval);
                    if l.restarts.len() + 1 == intervals && l.scan_start == self.scan_start {
                        use rayon::prelude::*;
                        let start = |i: usize| if i == 0 { l.scan_start } else { l.restarts[i - 1] + 2 };
                        let end = |i: usize| if i + 1 == intervals { l.eoi } else { l.restarts[i] };
                        let chunks = (rayon::current_num_threads() * 4).clamp(1, intervals);
                        let mut parts = Vec::with_capacity(chunks);
                        let mut rest = &mut out[..];
                        for c in 0..chunks {
                            let (a, b) = (c * intervals / chunks, (c + 1) * intervals / chunks);
                            let (m0, m1) = (a * self.interval, (b * self.interval).min(total));
                            let (head, tail) = rest.split_at_mut((m1 - m0) * n);
                            parts.push((start(a), end(b - 1), m0, m1 - m0, head));
                            rest = tail;
                        }
                        return parts
                            .into_par_iter()
                            .all(|(p, e, m0, count, out)| self.decode_range(data, p, e, m0, count, out));
                    }
                }
            }
            self.decode_serial(data, out)
        }

        /// [`decode`](Self::decode) in one pass (restarts handled in it).
        pub(super) fn decode_serial(&self, data: &[u8], out: &mut [u8]) -> bool {
            let (mw, mh) = self.mcus();
            if out.len() != mw * mh * self.components.len() {
                return false;
            }
            self.decode_range(data, self.scan_start, data.len(), 0, mw * mh, out)
        }
    }

    /// zune-jpeg's YCbCr to RGB conversion of one sample triple (to within
    /// rounding: the result is a preview).
    pub(super) fn ycbcr_to_rgb([y, cb, cr]: [u8; 3]) -> [u8; 3] {
        let (y, cb, cr) = (y as i32, cb as i32 - 128, cr as i32 - 128);
        let r = y + ((91881 * cr + 32768) >> 16);
        let g = y - ((22554 * cb + 46802 * cr - 32768) >> 16);
        let b = y + ((116130 * cb + 32768) >> 16);
        [r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8]
    }
}

#[cfg(test)]
mod pdfrust_tests {
    use super::*;
    use alloc::vec::Vec;

    /// A tiny JPEG claiming a huge frame is refused before its buffer is
    /// allocated; real images (the roll-up's 240 Mpx CMYK print images are tens
    /// of MB of JPEG) are not.
    #[test]
    fn implausible_output_sizes() {
        assert!(!plausible_jpeg_output(200, 65535 * 65535 * 4));
        assert!(!plausible_jpeg_output(1000, 30000 * 30000));
        assert!(plausible_jpeg_output(200, 16 << 20));
        assert!(plausible_jpeg_output(20 << 20, 240_000_000 * 4));
        assert!(!plausible_jpeg_output(usize::MAX, crate::filter::MAX_DECODED_LEN + 1));
    }

    std::thread_local! {
        /// Images this thread decoded through the parallel path.
        pub(super) static PARALLEL_DECODES: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    }

    /// The loop as it was upstream.
    fn reference(data: &mut [u8]) {
        for c in data.chunks_mut(4) {
            let y = c[0] as f32;
            let cb = c[1] as f32;
            let cr = c[2] as f32;
            c[0] = (434.456 - y - 1.402 * cr) as u8;
            c[1] = (119.541 - y + 0.344 * cb + 0.714 * cr) as u8;
            c[2] = (481.816 - y - 1.772 * cb) as u8;
        }
    }

    fn noise(len: usize) -> Vec<u8> {
        (0..len as u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect()
    }

    /// A minimal baseline JPEG encoder (for the tests only): no
    /// subsampling, quantization 1, DC plus a few low AC coefficients per
    /// block from a pseudo-random generator, restart markers every
    /// `interval` MCUs (0 = none), optional Adobe marker (`transform`).
    fn encode(w: usize, h: usize, comps: usize, interval: usize, adobe: Option<u8>, seed: u64) -> Vec<u8> {
        let mut s = seed | 1;
        let mut rnd = move |n: i32| -> i32 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s % (2 * n as u64 + 1)) as i32 - n
        };
        let mut out = vec![0xFF, 0xD8];
        let seg = |out: &mut Vec<u8>, marker: u8, body: &[u8]| {
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(body);
        };
        if let Some(t) = adobe {
            seg(&mut out, 0xEE, &[b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, t]);
        }
        let mut dqt = vec![0u8];
        dqt.extend_from_slice(&[1; 64]);
        seg(&mut out, 0xDB, &dqt);
        let mut sof = vec![8];
        sof.extend_from_slice(&(h as u16).to_be_bytes());
        sof.extend_from_slice(&(w as u16).to_be_bytes());
        sof.push(comps as u8);
        for c in 0..comps {
            sof.extend_from_slice(&[c as u8 + 1, 0x11, 0]);
        }
        seg(&mut out, 0xC0, &sof);
        // DC: categories 0..=11; AC: EOB and (run 0, size 1..=10). Every
        // code has 4 bits (canonical codes 0, 1, 2, ... in symbol order).
        let table = |class_id: u8, symbols: &[u8]| {
            let mut t = vec![class_id];
            let mut counts = [0u8; 16];
            counts[3] = symbols.len() as u8;
            t.extend_from_slice(&counts);
            t.extend_from_slice(symbols);
            t
        };
        let dc_symbols: Vec<u8> = (0..=11).collect();
        let ac_symbols: Vec<u8> = (0..=10).collect();
        seg(&mut out, 0xC4, &table(0x00, &dc_symbols));
        seg(&mut out, 0xC4, &table(0x10, &ac_symbols));
        if interval > 0 {
            seg(&mut out, 0xDD, &(interval as u16).to_be_bytes());
        }
        let mut sos = vec![comps as u8];
        for c in 0..comps {
            sos.extend_from_slice(&[c as u8 + 1, 0x00]);
        }
        sos.extend_from_slice(&[0, 63, 0]);
        seg(&mut out, 0xDA, &sos);

        // Entropy-coded data.
        struct Bits {
            out: Vec<u8>,
            acc: u32,
            n: u32,
        }
        impl Bits {
            fn put(&mut self, value: u32, len: u32) {
                for i in (0..len).rev() {
                    self.acc = (self.acc << 1) | ((value >> i) & 1);
                    self.n += 1;
                    if self.n == 8 {
                        let b = self.acc as u8;
                        self.out.push(b);
                        if b == 0xFF {
                            self.out.push(0);
                        }
                        self.acc = 0;
                        self.n = 0;
                    }
                }
            }
            fn flush(&mut self) {
                while self.n != 0 {
                    self.put(1, 1);
                }
            }
        }
        let category = |v: i32| 32 - v.unsigned_abs().leading_zeros();
        let mut bits = Bits { out: Vec::new(), acc: 0, n: 0 };
        let mcus = w.div_ceil(8) * h.div_ceil(8);
        let mut pred = vec![0i32; comps];
        for m in 0..mcus {
            if interval > 0 && m > 0 && m % interval == 0 {
                bits.flush();
                bits.out.extend_from_slice(&[0xFF, 0xD0 + ((m / interval - 1) % 8) as u8]);
                pred.iter_mut().for_each(|p| *p = 0);
            }
            for p in pred.iter_mut() {
                let dc = rnd(700);
                let diff = dc - *p;
                *p = dc;
                let s = category(diff);
                bits.put(s, 4);
                let v = if diff < 0 { (diff - 1) as u32 } else { diff as u32 };
                bits.put(v & ((1 << s) - 1), s);
                // A few non-zero AC coefficients, then EOB.
                let n_ac = rnd(2) + 2;
                for _ in 0..n_ac {
                    let mut ac = rnd(60);
                    if ac == 0 {
                        ac = 1;
                    }
                    let s = category(ac);
                    bits.put(s, 4);
                    let v = if ac < 0 { (ac - 1) as u32 } else { ac as u32 };
                    bits.put(v & ((1 << s) - 1), s);
                }
                bits.put(0, 4);
            }
        }
        bits.flush();
        out.extend_from_slice(&bits.out);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    fn decode_with(jpeg: &[u8], min_pixels: usize, keep_ycck: bool) -> Option<(DctHeader, Vec<u8>)> {
        let params = ImageDecodeParams {
            is_indexed: false,
            bpc: Some(8),
            num_components: None,
            target_dimension: None,
            width: u16::MAX as u32,
            height: u16::MAX as u32,
        };
        let mut buf = Vec::new();
        let header = decode_into_with(jpeg, &Dict::empty(), &params, keep_ycck, min_pixels, |h| {
            // Not zeroed, so both paths must write or zero every byte.
            buf = vec![0xA5; h.byte_len()];
            Some((&mut buf[..], false))
        })?;
        Some((header, buf))
    }

    /// The parallel decode of JPEGs with restart intervals of whole MCU rows
    /// gives the bytes of the serial decode: 1, 3 (YCbCr) and 4 (CMYK,
    /// YCCK) components, widths and heights that are not multiples of 8,
    /// intervals of one and of several rows, more and fewer intervals than
    /// chunks; and JPEGs it must not take (interval not a whole row, no
    /// restart markers, a damaged interval) decode as before.
    #[test]
    fn parallel_restart_decode_matches_serial() {
        let cases: &[(usize, usize, usize, usize, Option<u8>)] = &[
            // (width, height, components, interval in MCU rows, Adobe transform)
            (61, 45, 1, 1, None),
            (64, 64, 3, 1, None),
            (61, 45, 3, 2, None),
            (40, 17, 4, 1, Some(0)),
            (203, 397, 4, 1, Some(2)),
            (203, 397, 4, 3, Some(0)),
            (1001, 77, 4, 1, Some(2)),
            (16, 1000, 3, 1, None),
        ];
        for &(w, h, comps, rows, adobe) in cases {
            let jpeg = encode(w, h, comps, rows * w.div_ceil(8), adobe, (w * h + comps) as u64);
            let what = alloc::format!("{w}x{h}x{comps} interval {rows} rows {adobe:?}");
            let l = parallel::layout(&jpeg).unwrap_or_else(|| panic!("{what}: layout"));
            assert_eq!(l.restarts.len() + 1, h.div_ceil(8 * rows), "{what}");
            assert!(parallel::chunks(&l, 4).is_some(), "{what}");
            for keep_ycck in [false, true] {
                let before = PARALLEL_DECODES.with(|n| n.get());
                let (hs, serial) = decode_with(&jpeg, usize::MAX, keep_ycck).expect(&what);
                assert_eq!(PARALLEL_DECODES.with(|n| n.get()), before);
                let (hp, par) = decode_with(&jpeg, 0, keep_ycck).expect(&what);
                // The parallel path really ran.
                assert_eq!(PARALLEL_DECODES.with(|n| n.get()), before + 1, "{what}: not decoded in parallel");
                assert_eq!((hs.width, hs.height, hs.components, hs.ycck), (hp.width, hp.height, hp.components, hp.ycck));
                assert_eq!((hs.width as usize, hs.height as usize, hs.components), (w, h, comps));
                assert_eq!(hs.ycck, keep_ycck && adobe == Some(2), "{what}");
                assert!(serial == par, "{what}: parallel decode differs");
            }
            // Each chunk decodes on its own.
            let chunks = parallel::chunks(&l, 3).unwrap();
            for c in &chunks {
                let part = parallel::chunk_jpeg(&jpeg, &l, c);
                let (_, rows_px) = decode_with(&part, usize::MAX, true).expect("chunk");
                let (_, whole) = decode_with(&jpeg, usize::MAX, true).unwrap();
                let rb = w * comps;
                assert!(rows_px[..] == whole[c.rows.start * rb..c.rows.end * rb], "{what}: chunk {:?}", c.rows);
            }
        }

        // Not taken: an interval that is not a whole MCU row, no restart
        // markers, a JPEG cut short in the middle, a corrupted interval.
        let half_row = encode(64, 64, 3, 4, None, 7);
        let l = parallel::layout(&half_row).unwrap();
        assert!(parallel::chunks(&l, 4).is_none());
        let none = encode(64, 64, 3, 0, None, 7);
        assert!(parallel::layout(&none).is_none());
        let good = encode(203, 397, 4, 203usize.div_ceil(8), Some(2), 11);
        let l = parallel::layout(&good).unwrap();
        // Cut out the middle of interval 10: fewer bits than blocks.
        let mut damaged = good[..l.restarts[9] + 40].to_vec();
        damaged.extend_from_slice(&good[l.restarts[10] - 3..]);
        // Garbage in interval 20.
        let mut garbage = good.clone();
        for b in &mut garbage[l.restarts[19] + 2..l.restarts[19] + 30] {
            *b = 0x5A;
        }
        let truncated = good[..good.len() / 2].to_vec();
        for (name, jpeg) in [("half row", &half_row), ("damaged", &damaged), ("garbage", &garbage), ("truncated", &truncated)] {
            let serial = decode_with(jpeg, usize::MAX, false);
            let before = PARALLEL_DECODES.with(|n| n.get());
            let par = decode_with(jpeg, 0, false);
            std::println!(
                "{name}: decoded {}, in parallel {}",
                par.is_some(),
                PARALLEL_DECODES.with(|n| n.get()) > before
            );
            assert_eq!(serial.is_some(), par.is_some(), "{name}");
            if let (Some((_, a)), Some((_, b))) = (serial, par) {
                assert!(a == b, "{name}: differs");
            }
        }
    }

    fn decode_dc(jpeg: &[u8], keep_ycck: bool) -> Option<(DctHeader, Vec<u8>)> {
        let params = ImageDecodeParams {
            is_indexed: false,
            bpc: Some(8),
            num_components: None,
            target_dimension: None,
            width: u16::MAX as u32,
            height: u16::MAX as u32,
        };
        let mut buf = Vec::new();
        let header = decode_dc_into(jpeg, &Dict::empty(), &params, keep_ycck, |h| {
            buf = vec![0xA5; h.byte_len()];
            Some((&mut buf[..], false))
        })?;
        Some((header, buf))
    }

    /// Differences between a DC image and the 8x8 block means of the full
    /// decode: (max, mean) over blocks in which no sample of the full
    /// decode is clamped (0 or 255) and that lie wholly inside the image,
    /// and (max, mean) over all blocks.
    fn dc_vs_box(full: &[u8], w: usize, h: usize, n: usize, dc: &[u8]) -> ((u32, f64), (u32, f64)) {
        let (mw, mh) = (w.div_ceil(8), h.div_ceil(8));
        let (mut max_in, mut sum_in, mut cnt_in) = (0u32, 0f64, 0usize);
        let (mut max_all, mut sum_all) = (0u32, 0f64);
        for by in 0..mh {
            for bx in 0..mw {
                for c in 0..n {
                    let (mut s, mut k, mut clamped) = (0u32, 0u32, false);
                    for y in by * 8..(by * 8 + 8).min(h) {
                        for x in bx * 8..(bx * 8 + 8).min(w) {
                            let v = full[(y * w + x) * n + c];
                            clamped |= v == 0 || v == 255;
                            s += v as u32;
                            k += 1;
                        }
                    }
                    let mean = s as f64 / k as f64;
                    let d = (dc[(by * mw + bx) * n + c] as f64 - mean).abs();
                    max_all = max_all.max(d.round() as u32);
                    sum_all += d;
                    if !clamped && k == 64 {
                        max_in = max_in.max(d.round() as u32);
                        sum_in += d;
                        cnt_in += 1;
                    }
                }
            }
        }
        let all = (mw * mh * n) as f64;
        ((max_in, sum_in / cnt_in.max(1) as f64), (max_all, sum_all / all))
    }

    /// The DC image (one sample per block) equals the block means of the
    /// full decode, to within rounding where the full decode does not clamp;
    /// serial (no restart markers) and parallel (restart intervals, also
    /// ones that are not whole MCU rows) give the same bytes.
    #[test]
    fn dc_decode_matches_block_means() {
        let cases: &[(usize, usize, usize, usize, Option<u8>)] = &[
            (61, 45, 1, 8, None),
            (64, 64, 3, 8, None),
            (203, 397, 4, 26, Some(2)),
            (203, 397, 4, 78, Some(0)),
            (1001, 77, 3, 126, None),
            (203, 397, 4, 5, Some(2)),
            (203, 397, 4, 0, Some(2)),
        ];
        for &(w, h, comps, interval, adobe) in cases {
            let jpeg = encode(w, h, comps, interval, adobe, (w * 3 + h + comps) as u64);
            let what = alloc::format!("{w}x{h}x{comps} interval {interval} {adobe:?}");
            // Raw samples (YCCK kept) and, for 3 components without an
            // Adobe marker, RGB from YCbCr.
            let (full_h, full) = decode_with(&jpeg, usize::MAX, true).expect(&what);
            let (dc_h, dc) = decode_dc(&jpeg, true).expect(&what);
            assert_eq!((dc_h.width, dc_h.height), (w.div_ceil(8) as u32, h.div_ceil(8) as u32), "{what}");
            assert_eq!((dc_h.components, dc_h.ycck), (full_h.components, full_h.ycck), "{what}");
            assert_eq!(alloc::format!("{:?}", dc_h.color_space), alloc::format!("{:?}", full_h.color_space));
            let ((max_in, mean_in), (max_all, mean_all)) = dc_vs_box(&full, w, h, comps, &dc);
            std::println!("{what}: unclamped inner blocks max {max_in} mean {mean_in:.3}; all blocks max {max_all} mean {mean_all:.3}");
            let tolerance = if comps == 3 && adobe.is_none() { 2 } else { 1 };
            assert!(max_in <= tolerance, "{what}: {max_in}");
            // Converted YCCK equals converting the kept samples.
            if adobe == Some(2) {
                let (_, mut kept) = decode_dc(&jpeg, true).unwrap();
                ycck_to_cmyk(&mut kept);
                assert!(decode_dc(&jpeg, false).unwrap().1 == kept);
            }
        }
        // The parallel and the serial decoding of the same intervals agree:
        // a JPEG whose markers are removed decodes serially only.
        let jpeg = encode(203, 397, 4, 26, Some(2), 5);
        let l = parallel::layout(&jpeg).unwrap();
        assert_eq!(l.restarts.len() + 1, (26 * 50usize).div_ceil(26));
        let frame = dc::Frame::parse(&jpeg).unwrap();
        let mut serial = vec![0u8; 26 * 50 * 4];
        let mut whole = vec![1u8; 26 * 50 * 4];
        assert!(frame.decode(&jpeg, &mut whole));
        // Serial pass over the same data (restarts handled in-stream).
        assert!(frame.decode_serial(&jpeg, &mut serial));
        assert!(serial == whole);
        // Not handled: 3 components with an Adobe marker (zune-jpeg reads
        // them as CMYK and switches to its multi-band path while decoding),
        // progressive or arithmetic frames, subsampling.
        assert!(decode_dc(&encode(64, 64, 3, 8, Some(0), 3), true).is_none());
        let mut progressive = jpeg.clone();
        let sof = progressive.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        progressive[sof + 1] = 0xC2;
        assert!(decode_dc(&progressive, true).is_none());
        let mut sub = jpeg.clone();
        sub[sof + 11] = 0x22;
        assert!(decode_dc(&sub, true).is_none());
        // Damaged data fails or still gives a full-size image, never panics.
        let truncated = jpeg[..jpeg.len() / 2].to_vec();
        if let Some((h, d)) = decode_dc(&truncated, true) {
            assert_eq!(d.len(), h.byte_len());
        }
    }

    #[test]
    fn ycck_matches_upstream_loop() {
        // Every (y, cb, cr) combination once, then large odd-sized buffers that
        // take the parallel path (not a multiple of the chunk size).
        let mut all = Vec::with_capacity(256 * 256 * 256 * 4);
        for y in 0..=255u8 {
            for cb in 0..=255u8 {
                for cr in 0..=255u8 {
                    all.extend_from_slice(&[y, cb, cr, y ^ cb]);
                }
            }
        }
        let mut expected = all.clone();
        reference(&mut expected);
        ycck_to_cmyk(&mut all);
        assert!(all == expected);

        for pixels in [1, 3, 1001, 262_147, 1_234_567] {
            let mut data = noise(pixels * 4);
            let mut expected = data.clone();
            reference(&mut expected);
            ycck_to_cmyk(&mut data);
            assert!(data == expected, "{pixels} pixels");
        }
        // A trailing partial pixel of three samples is converted like upstream.
        let mut data = noise(1_048_579);
        let mut expected = data.clone();
        reference(&mut expected);
        ycck_to_cmyk(&mut data);
        assert!(data == expected);
    }
}