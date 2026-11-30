//! Results from decoding filtered data streams.

mod ascii_85;
pub(crate) mod ascii_hex;
#[cfg(feature = "images")]
mod ccitt;
#[cfg(feature = "images")]
pub(crate) mod dct;
#[cfg(feature = "images")]
mod jbig2;
#[cfg(feature = "images")]
mod jpx;
mod lzw_flate;
mod png;
mod run_length;

use crate::object::Dict;
use crate::object::Name;
use crate::object::dict::keys::*;
use crate::object::stream::{DecodeFailure, FilterResult, ImageDecodeParams};
use core::ops::Deref;

/// pdfrust: the most bytes any filter decodes one stream to. A stream that
/// would decode to more fails instead (a decompression bomb: Flate, LZW and
/// run-length data can expand a thousandfold and more, and a chain of
/// filters multiplies that). Large enough for any image a PDF reader can
/// show (a 240 megapixel CMYK print image is 960 MB).
pub(crate) const MAX_DECODED_LEN: usize = if usize::BITS >= 64 {
    2 << 30
} else {
    512 << 20
};

/// pdfrust: the most a deflate stream of `input_len` bytes can inflate to
/// (at least 2 bits per 258-byte match: 1032:1, plus a little for the
/// headers), never more than [`MAX_DECODED_LEN`]. No valid stream decodes
/// to more, so an output buffer is never sized beyond this from an
/// untrusted size hint.
#[cfg_attr(not(feature = "unsafe"), allow(dead_code))]
pub(crate) fn flate_output_bound(input_len: usize) -> usize {
    input_len
        .saturating_mul(1032)
        .saturating_add(1 << 16)
        .min(MAX_DECODED_LEN)
}

/// A data filter.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Filter {
    /// ASCII hexadecimal encoding.
    AsciiHexDecode,
    /// ASCII base-85 encoding.
    Ascii85Decode,
    /// Lempel-Ziv-Welch (LZW) compression.
    LzwDecode,
    /// DEFLATE compression (zlib/gzip).
    FlateDecode,
    /// Run-length encoding compression.
    RunLengthDecode,
    /// CCITT Group 3 or Group 4 fax compression.
    CcittFaxDecode,
    /// JBIG2 compression for bi-level images.
    Jbig2Decode,
    /// JPEG (DCT) compression.
    DctDecode,
    /// JPEG 2000 compression.
    JpxDecode,
    /// Encryption filter.
    Crypt,
}

impl Filter {
    pub(crate) fn from_name(name: Name<'_>) -> Option<Self> {
        match name.deref() {
            ASCII_HEX_DECODE | ASCII_HEX_DECODE_ABBREVIATION => Some(Self::AsciiHexDecode),
            ASCII85_DECODE | ASCII85_DECODE_ABBREVIATION => Some(Self::Ascii85Decode),
            LZW_DECODE | LZW_DECODE_ABBREVIATION => Some(Self::LzwDecode),
            FLATE_DECODE | FLATE_DECODE_ABBREVIATION => Some(Self::FlateDecode),
            RUN_LENGTH_DECODE | RUN_LENGTH_DECODE_ABBREVIATION => Some(Self::RunLengthDecode),
            CCITTFAX_DECODE | CCITTFAX_DECODE_ABBREVIATION => Some(Self::CcittFaxDecode),
            JBIG2_DECODE => Some(Self::Jbig2Decode),
            DCT_DECODE | DCT_DECODE_ABBREVIATION => Some(Self::DctDecode),
            JPX_DECODE => Some(Self::JpxDecode),
            CRYPT => Some(Self::Crypt),
            _ => None,
        }
    }

    /// pdfrust: [`apply`](Self::apply) for the last filter of an image
    /// stream: `FlateDecode` then gets the decoded size the image dictionary
    /// implies as a size hint (see `flate::decode_sized`); the same bytes.
    pub(crate) fn apply_last(
        &self,
        data: &[u8],
        params: &Dict<'_>,
        image_params: &ImageDecodeParams,
    ) -> Result<FilterResult<'static>, DecodeFailure> {
        match self {
            Self::FlateDecode => {
                use crate::object::dict::keys::PREDICTOR;
                let (w, h) = (image_params.width as usize, image_params.height as usize);
                let bits = image_params.num_components.unwrap_or(0) as usize * image_params.bpc.unwrap_or(0) as usize;
                let tag = usize::from(params.get::<u8>(PREDICTOR).is_some_and(|p| p >= 10));
                // pdfrust: only a hint, from the untrusted image dictionary;
                // `decode_sized` never allocates more than the data can
                // inflate to.
                let expected =
                    h.saturating_mul(w.saturating_mul(bits).div_ceil(8).saturating_add(tag));
                lzw_flate::flate::decode_sized(data, params, expected)
                    .map(FilterResult::from_data)
                    .ok_or(DecodeFailure::StreamDecode)
            }
            _ => self.apply(data, params, image_params),
        }
    }

    pub(crate) fn apply(
        &self,
        data: &[u8],
        params: &Dict<'_>,
        #[cfg_attr(not(feature = "images"), allow(unused))] image_params: &ImageDecodeParams,
    ) -> Result<FilterResult<'static>, DecodeFailure> {
        match self {
            Self::AsciiHexDecode => ascii_hex::decode(data)
                .map(FilterResult::from_data)
                .ok_or(DecodeFailure::StreamDecode),
            Self::Ascii85Decode => ascii_85::decode(data)
                .map(FilterResult::from_data)
                .ok_or(DecodeFailure::StreamDecode),
            Self::RunLengthDecode => run_length::decode(data)
                .map(FilterResult::from_data)
                .ok_or(DecodeFailure::StreamDecode),
            Self::LzwDecode => lzw_flate::lzw::decode(data, params)
                .map(FilterResult::from_data)
                .ok_or(DecodeFailure::StreamDecode),
            Self::FlateDecode => lzw_flate::flate::decode(data, params)
                .map(FilterResult::from_data)
                .ok_or(DecodeFailure::StreamDecode),
            #[cfg(feature = "images")]
            Self::DctDecode => {
                dct::decode(data, params, image_params).ok_or(DecodeFailure::ImageDecode)
            }
            #[cfg(feature = "images")]
            Self::CcittFaxDecode => {
                ccitt::decode(data, params, image_params).ok_or(DecodeFailure::ImageDecode)
            }
            #[cfg(feature = "images")]
            Self::Jbig2Decode => {
                jbig2::decode(data, params, image_params).ok_or(DecodeFailure::ImageDecode)
            }
            #[cfg(feature = "images")]
            Self::JpxDecode => jpx::decode(data, image_params).ok_or(DecodeFailure::ImageDecode),
            #[cfg(not(feature = "images"))]
            Self::DctDecode | Self::CcittFaxDecode | Self::Jbig2Decode | Self::JpxDecode => {
                Err(DecodeFailure::ImageDecode)
            }
            _ => Err(DecodeFailure::StreamDecode),
        }
    }
}
