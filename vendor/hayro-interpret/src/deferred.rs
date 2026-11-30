//! pdfrust: owned handles to images, for decoding them after interpretation.

use crate::cache::{Cache, CacheKey};
use crate::color::ColorSpace;
use crate::interpret::state::ActiveTransferFunction;
use crate::util::hash128;
use crate::x_object::ImageXObject;
use crate::{RasterImage, RenderingIntent, WarningSinkFn};
use hayro_syntax::object::{ObjectIdentifier, Stream};
use hayro_syntax::xref::XRef;

/// An owned, `Send + Sync + 'static` handle to a raster image, captured with
/// [`RasterImage::deferred`] while the image is drawn.
///
/// It keeps everything that decoding needs besides the PDF itself: the
/// object identifier of the image stream, the resolved colour space, the
/// transfer function of the graphics state, the interpolation flag, the
/// object cache and the warning sink. The image's `/Decode` array, soft mask
/// (`/SMask`, `/Mask`, `/SMaskInData`, `/Matte`) and filters are read from the
/// stream dictionary when it is decoded, exactly as they are for the live
/// image.
///
/// Decode it later with [`resolve`](Self::resolve), which turns it back into
/// a [`RasterImage`] of the same document; that supports both
/// [`RasterImage::with_rgba`] and [`RasterImage::decode_rgba8_premultiplied`]
/// and gives the same bytes as the live image did.
#[derive(Clone)]
pub struct DeferredImage {
    id: ObjectIdentifier,
    /// Guards against resolving with the `XRef` of another document.
    dict_hash: u128,
    cache_key: u128,
    width: u32,
    height: u32,
    color_space: Option<ColorSpace>,
    cache: Cache,
    interpolate: bool,
    transfer_function: Option<ActiveTransferFunction>,
    warning_sink: WarningSinkFn,
    substituted_cs: bool,
    rendering_intent: Option<RenderingIntent>,
}

impl DeferredImage {
    pub(crate) fn capture(image: &ImageXObject<'_>) -> Option<Self> {
        let dict = image.stream().dict();
        let id = dict.obj_id()?;

        Some(Self {
            id,
            dict_hash: hash128(dict.data()),
            cache_key: image.cache_key(),
            width: image.width(),
            height: image.height(),
            color_space: image.color_space.clone(),
            cache: image.cache.clone(),
            interpolate: image.interpolate,
            transfer_function: image.transfer_function.clone(),
            warning_sink: image.warning_sink.clone(),
            substituted_cs: image.substituted_cs,
            rendering_intent: image.rendering_intent,
        })
    }

    /// The image again, read from `xref`, which must be the `XRef` of the
    /// document the image was captured from (`Pdf::xref`, or `Page::xref` of
    /// any of its pages). Returns `None` if the object is not the same image
    /// stream there (for example with the `XRef` of another document).
    pub fn resolve<'a>(&self, xref: &'a XRef) -> Option<RasterImage<'a>> {
        let stream = xref.get::<Stream<'a>>(self.id)?;
        if hash128(stream.dict().data()) != self.dict_hash {
            return None;
        }

        Some(RasterImage(ImageXObject::from_parts(
            stream,
            self.width,
            self.height,
            self.color_space.clone(),
            self.cache.clone(),
            self.interpolate,
            self.transfer_function.clone(),
            self.warning_sink.clone(),
            self.substituted_cs,
            self.rendering_intent,
        )))
    }

    /// The object identifier of the image stream.
    pub fn object_id(&self) -> ObjectIdentifier {
        self.id
    }

    /// The width given by the image dictionary.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The height given by the image dictionary.
    pub fn height(&self) -> u32 {
        self.height
    }
}

/// The same key as the [`RasterImage`] it was captured from.
impl CacheKey for DeferredImage {
    fn cache_key(&self) -> u128 {
        self.cache_key
    }
}

#[allow(dead_code)]
fn _assert_thread_safe() {
    fn send_sync_static<T: Send + Sync + 'static>() {}
    send_sync_static::<DeferredImage>();
}
