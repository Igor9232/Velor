use super::decode::{DecodedImage, DecodedMask, decode_image, decode_image_rgba8, decode_mask};
use super::xobject_oc;
use crate::{RgbaInfo, WarningSinkFn};
use crate::cache::Cache;
use crate::color::{ColorSpace, DeviceDefaults};
use crate::context::Context;
use crate::RenderingIntent;
use crate::device::Device;
use crate::interpret::state::ActiveTransferFunction;
use crate::{BlendMode, CacheKey, Image, ImageDrawProps, RasterImage, StencilImage};
use hayro_syntax::object::dict::keys::*;
use hayro_syntax::object::{Name, Object, Stream};
use kurbo::Affine;

#[derive(Clone)]
pub(crate) struct ImageXObject<'a> {
    width: u32,
    height: u32,
    pub(crate) color_space: Option<ColorSpace>,
    pub(crate) cache: Cache,
    pub(crate) interpolate: bool,
    pub(crate) kind: ImageKind,
    pub(crate) stream: Stream<'a>,
    pub(crate) transfer_function: Option<ActiveTransferFunction>,
    pub(crate) warning_sink: WarningSinkFn,
    /// pdfrust: the colour space was replaced by a `/Default*` resource or
    /// the output intent profile (so the decode depends on the page).
    pub(crate) substituted_cs: bool,
    /// pdfrust: explicit rendering intent (`/Intent` on the image, or active
    /// `ri` / `/RI` in the graphics state) applied to ICC / CMYK conversions.
    pub(crate) rendering_intent: Option<RenderingIntent>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageKind {
    Image,
    Mask,
    StencilMask,
}

impl ImageKind {
    fn is_mask(self) -> bool {
        self != Self::Image
    }
}

impl<'a> ImageXObject<'a> {
    pub(crate) fn new(
        stream: &Stream<'a>,
        resolve_cs: impl FnOnce(&Name<'_>) -> Option<ColorSpace>,
        warning_sink: &WarningSinkFn,
        cache: &Cache,
        transfer_function: Option<ActiveTransferFunction>,
    ) -> Option<Self> {
        Self::new_inner(
            stream,
            resolve_cs,
            warning_sink,
            cache,
            ImageKind::Image,
            transfer_function,
        )
    }

    pub(crate) fn new_mask(
        stream: &Stream<'a>,
        warning_sink: &WarningSinkFn,
        cache: &Cache,
    ) -> Option<Self> {
        Self::new_inner(stream, |_| None, warning_sink, cache, ImageKind::Mask, None)
    }

    fn new_inner(
        stream: &Stream<'a>,
        resolve_cs: impl FnOnce(&Name<'_>) -> Option<ColorSpace>,
        warning_sink: &WarningSinkFn,
        cache: &Cache,
        mut kind: ImageKind,
        transfer_function: Option<ActiveTransferFunction>,
    ) -> Option<Self> {
        let dict = stream.dict();

        let is_stencil_mask = dict
            .get::<bool>(IM)
            .or_else(|| dict.get::<bool>(IMAGE_MASK))
            .unwrap_or(false);

        if is_stencil_mask {
            kind = ImageKind::StencilMask;
        }

        let image_cs = if kind.is_mask() {
            // Masks are always single-channel.
            Some(ColorSpace::device_gray())
        } else {
            let cs_obj = dict
                .get::<Object<'_>>(CS)
                .or_else(|| dict.get::<Object<'_>>(COLORSPACE));

            cs_obj
                .clone()
                .and_then(|c| ColorSpace::new(c, cache))
                // Inline images can also refer to color spaces by name.
                // Apparently, some PDF producers also do this for normal images,
                // though the PDF spec forbids it. See https://github.com/LaurenzV/hayro/pull/1311.
                .or_else(|| {
                    cs_obj
                        .and_then(|c| c.into_name())
                        .and_then(|n| resolve_cs(&n))
                })
        };

        let interpolate = dict
            .get::<bool>(I)
            .or_else(|| dict.get::<bool>(INTERPOLATE))
            .unwrap_or(false);

        let width = dict.get::<u32>(W).or_else(|| dict.get::<u32>(WIDTH))?;
        let height = dict.get::<u32>(H).or_else(|| dict.get::<u32>(HEIGHT))?;

        if width == 0 || height == 0 {
            return None;
        }

        Some(Self {
            width,
            cache: cache.clone(),
            height,
            color_space: image_cs,
            warning_sink: warning_sink.clone(),
            transfer_function,
            interpolate,
            stream: stream.clone(),
            kind,
            substituted_cs: false,
            rendering_intent: None,
        })
    }

    /// pdfrust: replace a device colour space given by name in the image
    /// dictionary (`/DeviceRGB`, `/RGB`, ...) by its `/Default*` substitute
    /// or the output intent profile. Masks and explicit (array) colour
    /// spaces are left alone.
    pub(crate) fn apply_device_defaults(&mut self, defaults: &DeviceDefaults) {
        if self.kind.is_mask() || defaults.is_empty() {
            return;
        }
        // pdfrust: also nested device spaces (an `/Indexed /DeviceRGB`
        // palette, a Separation's device alternate) and images without a
        // `/ColorSpace` whose JPEG or raw JPEG 2000 codestream gives the
        // number of components.
        let cs = match self.color_space.take() {
            Some(cs) => Some(cs),
            None => image_components(&self.stream).and_then(|n| match n {
                1 => Some(ColorSpace::device_gray()),
                3 => Some(ColorSpace::device_rgb()),
                4 => Some(ColorSpace::device_cmyk()),
                _ => None,
            }).filter(|cs| defaults.apply_nested(cs).is_some()),
        };
        if let Some(cs) = cs {
            match defaults.apply_nested(&cs) {
                Some(substituted) => {
                    self.substituted_cs = true;
                    self.color_space = Some(substituted);
                }
                None => self.color_space = Some(cs),
            }
        }
    }

    /// pdfrust: the image dictionary's `/Intent`, if any.
    pub(crate) fn rendering_intent(&self) -> Option<RenderingIntent> {
        let dict = self.stream.dict();
        dict.get::<Name<'_>>(INTENT)
            .map(|n| RenderingIntent::from_name(n.as_ref()))
    }

    pub(crate) fn draw<'b>(&self, context: &mut Context<'b>, device: &mut dyn Device<'b>) {
        if !context.ocg_state.is_visible() {
            return;
        }

        let has_oc = xobject_oc(self.stream.dict(), context);
        if !context.ocg_state.is_visible() {
            if has_oc {
                context.ocg_state.end_marked_content();
            }
            return;
        }

        let width = self.width as f64;
        let height = self.height as f64;

        context.save_state();
        context.pre_concat_affine(Affine::new([
            1.0 / width,
            0.0,
            0.0,
            -1.0 / height,
            0.0,
            1.0,
        ]));
        let transform = context.ctm();

        let has_alpha = self.has_mask();
        let overprint = crate::color::Overprint {
            on: context.compositing().overprint_fill,
            nonzero_mode: context.compositing().overprint_mode,
        };
        let own_intent = self.rendering_intent();
        let rendering_intent_explicit =
            own_intent.is_some() || context.compositing().rendering_intent_explicit;
        let rendering_intent = own_intent.unwrap_or(context.compositing().rendering_intent);
        let alpha_is_shape = context.compositing().alpha_is_shape;

        let mut soft_mask = std::mem::take(&mut context.compositing_mut().soft_mask);
        let blend_mode = std::mem::take(&mut context.compositing_mut().blend_mode);

        // If image has a soft mask, the soft mask from the graphics state
        // should be discarded.
        if has_alpha {
            soft_mask = None;
        }

        device.push_transparency_group(
            context.fill_paint().alpha,
            std::mem::take(&mut soft_mask),
            blend_mode,
        );

        // The transparency group already applies the fill alpha.
        context.fill_paint_mut().alpha = 1.0;

        let image = if self.kind.is_mask() {
            Image::Stencil(StencilImage {
                paint: context.get_paint(false),
                image_xobject: self.clone(),
            })
        } else {
            let mut img = self.clone();
            img.rendering_intent = (rendering_intent_explicit
                || rendering_intent != RenderingIntent::default())
            .then_some(rendering_intent);
            Image::Raster(RasterImage(img))
        };

        device.draw_image(
            image,
            ImageDrawProps {
                transform,
                soft_mask: None,
                blend_mode: BlendMode::default(),
                overprint,
                rendering_intent,
                rendering_intent_explicit,
                alpha_is_shape,
            },
        );
        device.pop_transparency_group();

        context.restore_state(device);

        if has_oc {
            context.ocg_state.end_marked_content();
        }
    }

    pub(crate) fn decoded_mask(&self, target_dimension: Option<(u32, u32)>) -> Option<DecodedMask> {
        if !self.kind.is_mask() {
            return None;
        }

        decode_mask(self, target_dimension)
    }

    pub(crate) fn decoded_image(
        &self,
        target_dimension: Option<(u32, u32)>,
    ) -> Option<DecodedImage> {
        if self.kind.is_mask() {
            return None;
        }

        decode_image(self, target_dimension)
    }

    /// pdfrust: see [`RasterImage::decode_rgba8_premultiplied`].
    pub(crate) fn decoded_rgba8<'c>(
        &self,
        target_dimension: Option<(u32, u32)>,
        alloc: impl FnOnce(&RgbaInfo) -> Option<(&'c mut [u8], bool)>,
    ) -> Option<RgbaInfo> {
        if self.kind.is_mask() {
            return None;
        }

        decode_image_rgba8(self, target_dimension, alloc)
    }

    /// pdfrust: rebuild a (non-mask) image from the parts a
    /// [`crate::DeferredImage`] keeps.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        stream: Stream<'a>,
        width: u32,
        height: u32,
        color_space: Option<ColorSpace>,
        cache: Cache,
        interpolate: bool,
        transfer_function: Option<ActiveTransferFunction>,
        warning_sink: WarningSinkFn,
        substituted_cs: bool,
        rendering_intent: Option<RenderingIntent>,
    ) -> Self {
        Self {
            width,
            height,
            color_space,
            cache,
            interpolate,
            kind: ImageKind::Image,
            stream,
            transfer_function,
            warning_sink,
            substituted_cs,
            rendering_intent,
        }
    }

    /// pdfrust: see [`RasterImage::decode_rgba8_preview`].
    pub(crate) fn decoded_rgba8_preview<'c>(
        &self,
        alloc: impl FnOnce(&RgbaInfo) -> Option<(&'c mut [u8], bool)> + Send,
    ) -> Option<RgbaInfo> {
        if self.kind.is_mask() {
            return None;
        }

        super::decode::decode_image_rgba8_preview(self, alloc)
    }

    /// pdfrust: see [`RasterImage::decode_key`].
    pub(crate) fn decode_key(&self) -> Option<u128> {
        if self.transfer_function.is_some()
            || self.substituted_cs
            || self
                .rendering_intent
                .is_some_and(|i| i != RenderingIntent::RelativeColorimetric)
        {
            return None;
        }
        if !self.kind.is_mask() {
            let dict = self.stream.dict();
            let cs = dict
                .get::<Object<'_>>(CS)
                .or_else(|| dict.get::<Object<'_>>(COLORSPACE));
            // A name that is not a colour space by itself was resolved
            // through the page's resources (see `new_inner`).
            if let Some(Object::Name(n)) = cs
                && ColorSpace::new(Object::Name(n), &self.cache).is_none()
            {
                return None;
            }
        }
        Some(self.cache_key())
    }

    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    pub(crate) fn stream(&self) -> &Stream<'a> {
        &self.stream
    }

    fn has_mask(&self) -> bool {
        let dict = self.stream.dict();

        dict.contains_key(SMASK_IN_DATA) || dict.contains_key(SMASK) || dict.contains_key(MASK)
    }
}

impl CacheKey for ImageXObject<'_> {
    fn cache_key(&self) -> u128 {
        self.stream.cache_key()
    }
}

/// pdfrust: the number of colour components of an image without
/// `/ColorSpace` whose only (or last) filter is `DCTDecode` (from the
/// frame header) or `JPXDecode` with a raw codestream (from the SIZ
/// marker; a JP2 file carries its own colour specification, which wins).
fn image_components(stream: &Stream<'_>) -> Option<u8> {
    let dict = stream.dict();
    let filter = match dict.get::<Object<'_>>(b"Filter".as_slice())? {
        Object::Name(n) => n.as_str().to_string(),
        Object::Array(a) => a.iter::<Name<'_>>().last()?.as_str().to_string(),
        _ => return None,
    };
    let data = stream.raw_data();
    match filter.as_str() {
        "DCTDecode" | "DCT" => jpeg_components(&data),
        "JPXDecode" => {
            // SOC FF4F then SIZ FF51: Lsiz(2) Rsiz(2) Xsiz.. (8 x u32) Csiz(2).
            (data.get(0..4)? == [0xFF, 0x4F, 0xFF, 0x51]).then_some(())?;
            let c = u16::from_be_bytes([*data.get(4 + 2 + 2 + 32)?, *data.get(4 + 2 + 2 + 33)?]);
            u8::try_from(c).ok()
        }
        _ => None,
    }
}

/// The component count of a JPEG's frame header.
fn jpeg_components(d: &[u8]) -> Option<u8> {
    let mut i = 2;
    (d.get(0..2)? == [0xFF, 0xD8]).then_some(())?;
    while i + 4 <= d.len() {
        if d[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = d[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if matches!(marker, 0xD0..=0xD9 | 0x01) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            return d.get(i + 9).copied();
        }
        i += 2 + len;
    }
    None
}
