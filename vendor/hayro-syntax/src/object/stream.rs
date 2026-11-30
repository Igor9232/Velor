//! Streams.

use crate::crypto::DecryptionTarget;
use crate::filter::Filter;
use crate::object::Dict;
use crate::object::Name;
use crate::object::dict::keys::{DECODE_PARMS, DP, F, FILTER, IDENTITY, LENGTH, NAME, TYPE};
use crate::object::{Array, ObjectIdentifier};
use crate::object::{Object, ObjectLike, ObjectRefLike};
use crate::reader::Reader;
use crate::reader::{Readable, ReaderContext, ReaderExt, Skippable};
use crate::trivia::is_white_space_character;
use crate::util::find_needle;
use alloc::borrow::Cow;
use alloc::vec::Vec;
use core::fmt::{Debug, Display, Formatter};
use smallvec::SmallVec;

#[cfg(feature = "images")]
pub use crate::filter::dct::{DctHeader, ycck_to_cmyk};

struct FiltersAndParams<'a> {
    filters: SmallVec<[Filter; 2]>,
    params: SmallVec<[Dict<'a>; 2]>,
}

/// A stream of arbitrary data.
#[derive(Clone)]
pub struct Stream<'a> {
    dict: Dict<'a>,
    data: &'a [u8],
}

impl PartialEq for Stream<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.dict == other.dict && self.data == other.data
    }
}

/// Additional parameters for decoding images.
#[derive(Clone, PartialEq, Default)]
pub struct ImageDecodeParams {
    /// Whether the color space of the image is an indexed color space.
    pub is_indexed: bool,
    /// The bits per component of the image, if that information is available.
    pub bpc: Option<u8>,
    /// The components per channel of the image, if that information is available.
    pub num_components: Option<u8>,
    /// A target resolution for the image. Note that this is only a hint so that
    /// in case it's possible, a version of the image will be extracted that
    /// is as close as possible to the hinted dimension.
    pub target_dimension: Option<(u32, u32)>,
    /// The width of the image as indicated by the image dictionary.
    pub width: u32,
    /// The height of the image as indicated by the image dictionary.
    pub height: u32,
}

impl<'a> Stream<'a> {
    pub(crate) fn new(data: &'a [u8], dict: Dict<'a>) -> Self {
        Self { dict, data }
    }

    fn filters_and_params(&self) -> FiltersAndParams<'a> {
        let mut collected_filters = SmallVec::new();
        let mut collected_params = SmallVec::new();

        if let Some(filter) = self
            .dict
            .get::<Name<'_>>(F)
            .or_else(|| self.dict.get::<Name<'_>>(FILTER))
            .and_then(Filter::from_name)
        {
            let params = self
                .dict
                .get::<Dict<'_>>(DP)
                .or_else(|| self.dict.get::<Dict<'_>>(DECODE_PARMS))
                .unwrap_or_default();

            collected_filters.push(filter);
            collected_params.push(params);
        } else if let Some(filters) = self
            .dict
            .get::<Array<'_>>(F)
            .or_else(|| self.dict.get::<Array<'_>>(FILTER))
        {
            let filters = filters.iter::<Name<'_>>().map(Filter::from_name);
            let mut params = self
                .dict
                .get::<Array<'_>>(DP)
                .or_else(|| self.dict.get::<Array<'_>>(DECODE_PARMS))
                .map(|a| a.iter::<Object<'_>>());

            for filter in filters {
                let params = params
                    .as_mut()
                    .and_then(|p| p.next())
                    .and_then(|p| p.into_dict())
                    .unwrap_or_default();

                if let Some(filter) = filter {
                    collected_filters.push(filter);
                    collected_params.push(params);
                }
            }
        }

        FiltersAndParams {
            filters: collected_filters,
            params: collected_params,
        }
    }

    /// Return the raw, decrypted data of the stream.
    ///
    /// Stream filters will not be applied. If the data cannot be decrypted
    /// (damaged data, an unknown crypt filter), this is empty; use
    /// [`try_raw_data`](Self::try_raw_data) to tell that apart from an
    /// empty stream.
    pub fn raw_data(&self) -> Cow<'a, [u8]> {
        self.try_raw_data().unwrap_or_default()
    }

    /// pdfrust: [`raw_data`](Self::raw_data), failing with
    /// [`DecodeFailure::Decryption`] when the data cannot be decrypted
    /// instead of returning nothing.
    ///
    /// Not decrypted (ISO 32000-2, 7.6): cross-reference streams, and
    /// metadata streams (`/Type /Metadata`) of a document whose encryption
    /// dictionary says `/EncryptMetadata false`.
    pub fn try_raw_data(&self) -> Result<Cow<'a, [u8]>, DecodeFailure> {
        let ctx = self.dict.ctx();

        if !ctx.xref().needs_decryption(ctx) || self.data.is_empty() {
            return Ok(Cow::Borrowed(self.data));
        }

        // pdfrust: `/Type` is a name (upstream compared it as a string, so
        // cross-reference streams were "decrypted" too).
        match self.dict.get::<Name<'_>>(TYPE).as_deref() {
            Some(b"XRef") => return Ok(Cow::Borrowed(self.data)),
            Some(b"Metadata") if !ctx.xref().encrypts_metadata() => {
                return Ok(Cow::Borrowed(self.data));
            }
            _ => {}
        }

        let crypt_filter = self.crypt_filter();
        let target = match &crypt_filter {
            Some(name) => DecryptionTarget::Named(name),
            None => DecryptionTarget::Stream,
        };

        match self.dict.obj_id() {
            Some(obj_id) => ctx
                .xref()
                .decrypt(obj_id, self.data, target)
                .map(Cow::Owned)
                .ok_or(DecodeFailure::Decryption),
            // Should not be reachable, as streams always have IDs.
            None => Ok(Cow::Borrowed(self.data)),
        }
    }

    /// Return the raw, underlying dictionary of the stream.
    pub fn dict(&self) -> &Dict<'a> {
        &self.dict
    }

    /// Return the object identifier of the stream.
    pub fn obj_id(&self) -> ObjectIdentifier {
        self.dict.obj_id().unwrap_or_else(|| {
            // In theory shouldn't ever happen, but could theoretically be
            // triggered in a crafted PDF.
            ObjectIdentifier::new(0, 0)
        })
    }

    /// Return the filters that are applied to the stream.
    pub fn filters(&self) -> SmallVec<[Filter; 2]> {
        self.filters_and_params().filters
    }

    /// Return the decoded data of the stream.
    ///
    /// Note that the result of this method will not be cached, so calling it multiple
    /// times is expensive.
    pub fn decoded(&self) -> Result<Cow<'a, [u8]>, DecodeFailure> {
        self.decoded_image(&ImageDecodeParams::default())
            .map(|r| r.data)
    }

    /// Return the decoded data of a stream that isn't an image.
    ///
    /// Fails with [`DecodeFailure::ImageDecode`] if the stream uses an image filter
    /// (`DCTDecode`, `JPXDecode`, `JBIG2Decode` or `CCITTFaxDecode`). Use
    /// [`Stream::decoded_image`] for those.
    pub fn decoded_data(&self) -> Result<Cow<'a, [u8]>, DecodeFailure> {
        if self.filters().iter().any(|filter| {
            matches!(
                filter,
                Filter::DctDecode
                    | Filter::JpxDecode
                    | Filter::Jbig2Decode
                    | Filter::CcittFaxDecode
            )
        }) {
            return Err(DecodeFailure::ImageDecode);
        }

        self.decoded()
    }

    /// Return the decoded data of the stream, and return image metadata
    /// if available.
    pub fn decoded_image(
        &self,
        image_params: &ImageDecodeParams,
    ) -> Result<FilterResult<'a>, DecodeFailure> {
        if matches!(
            self.dict.get::<Object<'_>>(F),
            Some(Object::String(_) | Object::Dict(_))
        ) {
            return Err(DecodeFailure::StreamDecode);
        }

        let data = self.try_raw_data()?;
        let filters_and_params = self.filters_and_params();

        let mut current: Option<FilterResult<'a>> = None;

        for (i, (filter, params)) in filters_and_params
            .filters
            .iter()
            .zip(filters_and_params.params.iter())
            .enumerate()
        {
            if i == 0 && *filter == Filter::Crypt {
                continue;
            }

            let input = current.as_ref().map(|c| c.data.as_ref()).unwrap_or(&data);
            // pdfrust: the last filter's output is the image data.
            let new = if i + 1 == filters_and_params.filters.len() {
                filter.apply_last(input, params, image_params)?
            } else {
                filter.apply(input, params, image_params)?
            };
            current = Some(new);
        }

        Ok(current.unwrap_or(FilterResult {
            data,
            image_data: None,
        }))
    }

    /// pdfrust: decode a JPEG image stream into a buffer the caller provides.
    ///
    /// Only for streams whose only filter is `DCTDecode` (possibly after a
    /// leading `Crypt`); returns `None` for any other stream, without calling
    /// `alloc`. Otherwise the JPEG headers are read, `alloc` is called with
    /// the size of the decoded image and returns a buffer of at least
    /// [`DctHeader::byte_len`] bytes, and the image is decoded into that
    /// prefix: the same bytes [`decoded_image`](Self::decoded_image) returns
    /// in `FilterResult::data`, with `ImageData` fields as in the header.
    /// Returns `None` (buffer content unspecified) if decoding fails, where
    /// `decoded_image` fails too.
    ///
    /// `alloc` also says whether the buffer is already zero-filled (a fresh
    /// `vec![0; n]`, a new memory-mapped file); if not, it is zeroed before
    /// decoding (the decoder leaves some bytes untouched for a few damaged
    /// files, which then read as zero like upstream's zeroed `Vec`).
    ///
    /// With `keep_ycck`, a YCCK JPEG is left as YCCK samples (the header
    /// says so in [`DctHeader::ycck`]) and the caller must convert them with
    /// [`ycck_to_cmyk`](crate::object::stream::ycck_to_cmyk) to get the
    /// CMYK samples `decoded_image` returns.
    #[cfg(feature = "images")]
    pub fn decode_dct_into<'b>(
        &self,
        image_params: &ImageDecodeParams,
        keep_ycck: bool,
        alloc: impl FnOnce(&DctHeader) -> Option<(&'b mut [u8], bool)>,
    ) -> Option<DctHeader> {
        if matches!(
            self.dict.get::<Object<'_>>(F),
            Some(Object::String(_) | Object::Dict(_))
        ) {
            return None;
        }

        let FiltersAndParams { filters, params } = self.filters_and_params();
        let skip = usize::from(filters.first() == Some(&Filter::Crypt));
        if filters.len() != skip + 1 || filters[skip] != Filter::DctDecode {
            return None;
        }

        let data = self.try_raw_data().ok()?;
        crate::filter::dct::decode_into(&data, &params[skip], image_params, keep_ycck, alloc)
    }

    /// pdfrust: like [`decode_dct_into`](Self::decode_dct_into), but decode
    /// the JPEG at 1/8 of its size from the DC coefficients of its blocks
    /// (one sample per 8x8 block: the block's mean, without an IDCT): the
    /// header has the size `ceil(w / 8) x ceil(h / 8)`, the samples are in
    /// the layout and colour space of the full decode. For previews; it is
    /// several times faster than the full decode. Only baseline and
    /// extended sequential Huffman JPEGs of 8-bit samples without
    /// subsampling and with one scan; `None` for anything else (without
    /// calling `alloc`) or if the data is damaged. The buffer need not be
    /// zeroed; every byte is written.
    #[cfg(feature = "images")]
    pub fn decode_dct_dc_into<'b>(
        &self,
        image_params: &ImageDecodeParams,
        keep_ycck: bool,
        alloc: impl FnOnce(&DctHeader) -> Option<(&'b mut [u8], bool)>,
    ) -> Option<DctHeader> {
        if matches!(
            self.dict.get::<Object<'_>>(F),
            Some(Object::String(_) | Object::Dict(_))
        ) {
            return None;
        }

        let FiltersAndParams { filters, params } = self.filters_and_params();
        let skip = usize::from(filters.first() == Some(&Filter::Crypt));
        if filters.len() != skip + 1 || filters[skip] != Filter::DctDecode {
            return None;
        }

        let data = self.try_raw_data().ok()?;
        crate::filter::dct::decode_dc_into(&data, &params[skip], image_params, keep_ycck, alloc)
    }

    /// pdfrust: decode a `FlateDecode` stream (possibly after a leading
    /// `Crypt`) without a predictor piecewise: `chunk` is called with
    /// consecutive pieces of the decoded data (the bytes
    /// [`decoded`](Self::decoded) returns) and may return `false` to stop.
    /// Returns the number of bytes decoded, or `None` for any other stream
    /// or when the data is not a valid zlib stream (where `decoded` may
    /// still recover something). Nothing of the size of the decoded data is
    /// allocated.
    #[cfg(feature = "unsafe")]
    pub fn decode_flate_chunks(&self, mut chunk: impl FnMut(&[u8]) -> bool) -> Option<usize> {
        use crate::object::dict::keys::PREDICTOR;
        use std::io::Read;

        if matches!(
            self.dict.get::<Object<'_>>(F),
            Some(Object::String(_) | Object::Dict(_))
        ) {
            return None;
        }
        let FiltersAndParams { filters, params } = self.filters_and_params();
        let skip = usize::from(filters.first() == Some(&Filter::Crypt));
        if filters.len() != skip + 1 || filters[skip] != Filter::FlateDecode {
            return None;
        }
        if params[skip].get::<u8>(PREDICTOR).is_some_and(|p| p != 1) {
            return None;
        }
        let data = self.try_raw_data().ok()?;
        let mut decoder = flate2::read::ZlibDecoder::new(&data[..]);
        let mut buf = alloc::vec![0u8; 1 << 18];
        let mut total = 0;
        loop {
            let n = decoder.read(&mut buf).ok()?;
            if n == 0 {
                return Some(total);
            }
            total += n;
            // pdfrust: the same limit as for `decoded` (a decompression
            // bomb fails rather than feeding the consumer without end).
            if total > crate::filter::MAX_DECODED_LEN {
                return None;
            }
            if !chunk(&buf[..n]) {
                return Some(total);
            }
        }
    }

    fn crypt_filter(&self) -> Option<Name<'a>> {
        let FiltersAndParams { filters, params } = self.filters_and_params();

        (filters.first() == Some(&Filter::Crypt)).then(|| {
            params
                .first()
                .and_then(|params| params.get::<Name<'a>>(NAME))
                .unwrap_or(Name::new_unescaped(IDENTITY))
        })
    }
}

impl Debug for Stream<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        write!(f, "Stream (len: {:?})", self.data.len())
    }
}

impl Display for Stream<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        write!(f, "Stream (len: {})", self.data.len())
    }
}

impl Skippable for Stream<'_> {
    fn skip(_: &mut Reader<'_>, _: bool) -> Option<()> {
        // A stream can never appear in a dict/array, so it should never be skipped.

        None
    }
}

impl<'a> Readable<'a> for Stream<'a> {
    fn read(r: &mut Reader<'a>, ctx: &ReaderContext<'a>) -> Option<Self> {
        let dict = r.read_with_context::<Dict<'_>>(ctx)?;
        let offset = r.offset();
        parse_proper(r, &dict).or_else(|| {
            r.jump(offset);
            parse_fallback(r, &dict)
        })
    }
}

#[derive(Debug, Copy, Clone)]
/// A failure that can occur during decoding a data stream.
pub enum DecodeFailure {
    /// An image stream failed to decode.
    ImageDecode,
    /// A data stream failed to decode.
    StreamDecode,
    /// A failure occurred while decrypting a file.
    Decryption,
    /// An unknown failure occurred.
    Unknown,
}

/// An image color space.
#[derive(Debug, Copy, Clone)]
pub enum ImageColorSpace {
    /// Grayscale color space.
    Gray,
    /// RGB color space.
    Rgb,
    /// CMYK color space.
    Cmyk,
    /// An unknown color space.
    Unknown(u8),
}

/// Additional data that is extracted from some image streams.
pub struct ImageData {
    /// An optional alpha channel of the image.
    pub alpha: Option<Vec<u8>>,
    /// The color space of the image.
    pub color_space: Option<ImageColorSpace>,
    /// The bits per component of the image.
    pub bits_per_component: u8,
    /// The width of the image.
    pub width: u32,
    /// The height of the image.
    pub height: u32,
}

/// The result of applying a filter.
pub struct FilterResult<'a> {
    /// The decoded data.
    pub data: Cow<'a, [u8]>,
    /// Additional data that is extracted from JPX image streams.
    pub image_data: Option<ImageData>,
}

impl FilterResult<'_> {
    pub(crate) fn from_data(data: Vec<u8>) -> Self {
        Self {
            data: Cow::Owned(data),
            image_data: None,
        }
    }
}

fn parse_proper<'a>(r: &mut Reader<'a>, dict: &Dict<'a>) -> Option<Stream<'a>> {
    let length = dict.get::<u32>(LENGTH)?;

    r.skip_white_spaces_and_comments();
    r.forward_tag(b"stream")?;
    r.forward_tag(b"\n")
        .or_else(|| r.forward_tag(b"\r\n"))
        .or_else(|| r.forward_tag(b"\r"))?;
    let data = r.read_bytes(length as usize)?;
    r.skip_white_spaces();
    r.forward_tag(b"endstream")?;

    Some(Stream::new(data, dict.clone()))
}

fn parse_fallback<'a>(r: &mut Reader<'a>, dict: &Dict<'a>) -> Option<Stream<'a>> {
    r.skip_white_spaces_and_comments();
    r.forward_tag(b"stream")?;

    r.forward_tag(b"\n")
        .or_else(|| r.forward_tag(b"\r\n"))
        // Technically not allowed, but no reason to not try it.
        .or_else(|| r.forward_tag(b"\r"))?;

    // TODO: This search can take quadratic time in total when many streams with a wrong length
    // have no `endstream` after them, or only a distant one.
    let tail = r.tail()?;
    let endstream_offset = find_needle(tail, b"endstream")?;
    let data_end = trim_trailing_ascii_whitespace(&tail[..endstream_offset]);
    let data = tail.get(..data_end)?;

    r.read_bytes(endstream_offset)?;
    r.skip_white_spaces();
    r.forward_tag(b"endstream")?;

    Some(Stream::new(data, dict.clone()))
}

fn trim_trailing_ascii_whitespace(data: &[u8]) -> usize {
    let mut end = data.len();

    while data
        .get(end.wrapping_sub(1))
        .copied()
        .is_some_and(is_white_space_character)
    {
        end -= 1;
    }

    end
}

impl<'a> TryFrom<Object<'a>> for Stream<'a> {
    type Error = ();

    fn try_from(value: Object<'a>) -> Result<Self, Self::Error> {
        match value {
            Object::Stream(s) => Ok(s),
            _ => Err(()),
        }
    }
}

impl<'a> ObjectLike<'a> for Stream<'a> {}
impl<'a> ObjectRefLike<'a> for Stream<'a> {
    fn cast_ref<'b>(obj: &'b Object<'a>) -> Option<&'b Self> {
        match obj {
            Object::Stream(stream) => Some(stream),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::object::Stream;
    use crate::reader::Reader;
    use crate::reader::{ReaderContext, ReaderExt};

    #[test]
    fn display() {
        let mut reader = Reader::new(b"<< /Length 3 >> stream\nabc\nendstream");
        let stream = reader
            .read_with_context::<Stream<'_>>(&ReaderContext::dummy())
            .unwrap();

        assert_eq!(format!("{stream}"), "Stream (len: 3)");
    }

    #[test]
    fn stream() {
        let data = b"<< /Length 10 >> stream\nabcdefghij\nendstream";
        let mut r = Reader::new(data);
        let stream = r
            .read_with_context::<Stream<'_>>(&ReaderContext::dummy())
            .unwrap();

        assert_eq!(stream.data, b"abcdefghij");
    }

    #[test]
    fn stream_fallback() {
        let data = b"<< /Length 999 >> stream\nabcdefghij\nendstream";
        let mut r = Reader::new(data);
        let stream = r
            .read_with_context::<Stream<'_>>(&ReaderContext::dummy())
            .unwrap();

        assert_eq!(stream.data, b"abcdefghij");
    }

    #[test]
    fn stream_with_external_file() {
        let data = b"<< /Length 3 /F (data.bin) >> stream\nabc\nendstream";
        let mut r = Reader::new(data);
        let stream = r
            .read_with_context::<Stream<'_>>(&ReaderContext::dummy())
            .unwrap();

        assert_eq!(stream.data, b"abc");
        assert!(stream.dict().contains_key(crate::object::dict::keys::F));
        assert!(stream.decoded().is_err());
    }

    #[test]
    fn inline_filter_abbreviation_still_decodes() {
        let mut r = Reader::new(b"<< /F /AHx >>");
        let dict = r
            .read_with_context::<crate::object::Dict<'_>>(&ReaderContext::dummy())
            .unwrap();
        let stream = Stream::new(b"41>", dict);

        assert_eq!(stream.decoded().unwrap().as_ref(), b"A");
    }
}
