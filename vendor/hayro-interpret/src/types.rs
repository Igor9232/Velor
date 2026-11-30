use crate::CacheKey;
use crate::DeferredImage;
use crate::color::Color;
use crate::pattern::Pattern;
use crate::util::hash128;
use crate::x_object::ImageXObject;
use crate::x_object::soft_mask::SoftMask;
use hayro_syntax::object::Stream;
use kurbo::{Affine, BezPath, Cap, Join};
use smallvec::{SmallVec, smallvec};

/// A clip path.
#[derive(Debug, Clone)]
pub struct ClipPath {
    /// The clipping path.
    pub path: BezPath,
    /// The fill rule.
    pub fill: FillRule,
}

impl CacheKey for ClipPath {
    fn cache_key(&self) -> u128 {
        hash128(&(&self.path.to_svg(), &self.fill))
    }
}

/// A stencil image.
pub struct StencilImage<'a, 'b> {
    pub(crate) paint: Paint<'a>,
    pub(crate) image_xobject: ImageXObject<'b>,
}

impl<'a, 'b> StencilImage<'a, 'b> {
    /// Perform some operation with the stencil data of the image.
    ///
    /// The second argument allows you to give the image decoder a hint for
    /// what resolution of the image you want to have. Note that this does not
    /// mean that the resulting image will have that dimension. Instead, it allows
    /// the image decoder to extract a lower-resolution version of the image in
    /// certain cases.
    pub fn with_stencil(
        &self,
        func: impl FnOnce(LumaData, &Paint<'a>),
        target_dimension: Option<(u32, u32)>,
    ) {
        if let Some(decoded) = self.image_xobject.decoded_mask(target_dimension) {
            func(decoded.luma, &self.paint);
        }
    }

    /// Return the underlying stream object.
    ///
    /// This allows you to get access to the raw encoded image data, without doing any decoding.
    pub fn stream(&self) -> &Stream<'b> {
        self.image_xobject.stream()
    }

    /// pdfrust: the paint the stencil is drawn with (what
    /// [`with_stencil`](Self::with_stencil) passes to its callback), without
    /// decoding the mask, so a caller can look up an already coloured
    /// stencil first.
    pub fn paint(&self) -> &Paint<'a> {
        &self.paint
    }

    /// pdfrust: a key that determines the decoded mask (the same for every
    /// page of a document that draws this stencil with the same key), or
    /// `None` if the decode depends on the graphics state (see
    /// [`RasterImage::decode_key`]). The paint is not part of it.
    pub fn decode_key(&self) -> Option<u128> {
        self.image_xobject.decode_key()
    }

    /// pdfrust: the mask without its paint (which is not `Sync`), to decode
    /// it on another thread: [`StencilMask::decode`] gives what
    /// [`with_stencil`](Self::with_stencil) passes to its callback.
    pub fn mask(&self) -> StencilMask<'b> {
        StencilMask(self.image_xobject.clone())
    }

    // These are hidden since clients are supposed to call get the
    // width/height from `LumaData` instead.
    #[doc(hidden)]
    pub fn width(&self) -> u32 {
        self.image_xobject.width()
    }

    #[doc(hidden)]
    pub fn height(&self) -> u32 {
        self.image_xobject.height()
    }
}

/// pdfrust: the mask of a [`StencilImage`], from [`StencilImage::mask`].
pub struct StencilMask<'b>(ImageXObject<'b>);

impl<'b> StencilMask<'b> {
    /// The decoded mask, as [`StencilImage::with_stencil`] gives it.
    pub fn decode(&self, target_dimension: Option<(u32, u32)>) -> Option<LumaData> {
        self.0.decoded_mask(target_dimension).map(|d| d.luma)
    }

    /// pdfrust: the mask's image stream (as [`StencilImage::stream`]).
    pub fn stream(&self) -> &Stream<'b> {
        self.0.stream()
    }
}

impl CacheKey for StencilImage<'_, '_> {
    fn cache_key(&self) -> u128 {
        self.image_xobject.cache_key()
    }
}

/// A raster image.
pub struct RasterImage<'a>(pub(crate) ImageXObject<'a>);

impl RasterImage<'_> {
    /// Perform some operation with the RGB and alpha channel of the image.
    ///
    /// The second argument allows you to give the image decoder a hint for
    /// what resolution of the image you want to have. Note that this does not
    /// mean that the resulting image will have that dimension. Instead, it allows
    /// the image decoder to extract a lower-resolution version of the image in
    /// certain cases.
    pub fn with_rgba(
        &self,
        func: impl FnOnce(ImageData, Option<LumaData>),
        target_dimension: Option<(u32, u32)>,
    ) {
        if let Some(decoded) = self.0.decoded_image(target_dimension) {
            func(decoded.image, decoded.alpha);
        }
    }

    /// pdfrust: decode the image straight into premultiplied RGBA8.
    ///
    /// The result is, byte for byte, what [`with_rgba`](Self::with_rgba)
    /// followed by this composition gives: the colour plane (RGB or gray) and
    /// the alpha plane are combined at the size of the larger of the two
    /// (`max` of the widths and of the heights), scaling whichever plane is
    /// smaller with nearest-neighbour sampling (source column
    /// `min(x * sw / dw, sw - 1)`, same for rows); each colour channel is
    /// premultiplied as `(c * a + 127) / 255`; alpha is 255 when the image has
    /// no alpha channel.
    ///
    /// Colour conversion, transfer function, `/Matte` and premultiplication
    /// run in parallel strips of rows straight into the output, so no
    /// full-size RGB buffer is ever allocated.
    ///
    /// Once the size is known, `alloc` is called (at most once) with it and
    /// must return a buffer of exactly [`RgbaInfo::byte_len`] bytes (for
    /// example a memory-mapped file) and whether that buffer is already
    /// zero-filled. Every byte of it is overwritten, so it need not be
    /// zeroed; but the JPEG path decodes into it first and must zero a
    /// buffer that is not (a fresh `vec![0; n]` or a new mapped file is, and
    /// saying so saves a full write pass). `alloc` may return `None` to give
    /// up. The
    /// `width`/`height` it is given are final; use the returned `RgbaInfo`
    /// for the other fields (`interpolate` can still change if the soft mask
    /// turns out to be undecodable).
    ///
    /// For a CMYK JPEG whose soft mask is not larger than the image (the
    /// usual print image), the JPEG is decoded straight into that buffer and
    /// converted in place, so besides the buffer only the soft mask is held
    /// in memory. `alloc` is called from the calling thread; decoding uses
    /// the rayon thread pool.
    ///
    /// Returns `None` if the image could not be decoded, if `alloc` gave up
    /// or returned a buffer of the wrong size, or if the image is one of the
    /// rare cases this path does not reproduce exactly (an ICC profile with
    /// an `sRGB` device model but not 3 components). The caller should then
    /// use [`with_rgba`](Self::with_rgba), which also reports whether the
    /// image can be decoded at all. When `alloc` was called and `None` is
    /// returned, the buffer content is unspecified.
    pub fn decode_rgba8_premultiplied<'b>(
        &self,
        target_dimension: Option<(u32, u32)>,
        alloc: impl FnOnce(&RgbaInfo) -> Option<(&'b mut [u8], bool)>,
    ) -> Option<RgbaInfo> {
        self.0.decoded_rgba8(target_dimension, alloc)
    }

    /// pdfrust: a preview of a JPEG image at 1/8 of its size, premultiplied
    /// RGBA8 like [`decode_rgba8_premultiplied`](Self::decode_rgba8_premultiplied)
    /// (and with the same `alloc` contract), several times faster than the
    /// full decode.
    ///
    /// The colour samples are the DC image of the JPEG
    /// (`Stream::decode_dct_dc_into`: one sample per 8x8 block, the block's
    /// mean); they go through the same colour path as the full decode (YCCK,
    /// `/Decode`, colour space, transfer function). The soft mask is reduced
    /// to the same size by averaging (one sample per output pixel, the mean
    /// of the mask samples it covers) and applied the same way (matte,
    /// premultiplication). The result is `ceil(w / 8) x ceil(h / 8)` pixels
    /// ([`RgbaInfo::width`]); its [`RgbaInfo::scale`] makes it cover the
    /// image's unit square, like the full image. It is meant to be shown
    /// interpolated (`interpolate` is set).
    ///
    /// `None` for anything but a baseline JPEG without subsampling (see
    /// `decode_dct_dc_into`), for a colour key mask or `/SMaskInData`, and
    /// where the preview could not be made consistently.
    pub fn decode_rgba8_preview<'b>(
        &self,
        alloc: impl FnOnce(&RgbaInfo) -> Option<(&'b mut [u8], bool)> + Send,
    ) -> Option<RgbaInfo> {
        self.0.decoded_rgba8_preview(alloc)
    }

    /// pdfrust: an owned handle to this image that can be decoded later, on
    /// any thread, without interpreting the page again (see
    /// [`DeferredImage`]).
    ///
    /// `None` for images that are not an indirect object (inline images),
    /// which can only be decoded while the page is being interpreted.
    pub fn deferred(&self) -> Option<DeferredImage> {
        DeferredImage::capture(&self.0)
    }

    /// pdfrust: a key that determines the decoded image within one
    /// document: images with the same key decode to the same pixels on any
    /// page ([`with_rgba`](Self::with_rgba) and
    /// [`decode_rgba8_premultiplied`](Self::decode_rgba8_premultiplied)),
    /// so a viewer can share them between pages.
    ///
    /// It is the [`CacheKey`] of the image stream (its object number, or
    /// for an inline image its dictionary and data), for an image whose
    /// decode depends on nothing else. `None` when it also depends on the
    /// graphics state or the page: a transfer function is active (`/TR`),
    /// or the colour space is a name that is not a device colour space (an
    /// inline image's, or an invalid image dictionary's, reference to the
    /// page's colour space resources).
    pub fn decode_key(&self) -> Option<u128> {
        self.0.decode_key()
    }

    /// Return the underlying stream object.
    ///
    /// This allows you to get access to the raw encoded image data, without doing any decoding.
    pub fn stream(&self) -> &Stream<'_> {
        self.0.stream()
    }

    /// pdfrust: bits per colour component from the image dictionary (or the
    /// filter's natural depth when omitted: 1 for CCITT/JBIG2, else 8).
    pub fn bits_per_component(&self) -> u8 {
        use hayro_syntax::Filter;
        use hayro_syntax::object::dict::keys::{BPC, BITS_PER_COMPONENT};
        let dict = self.0.stream().dict();
        if let Some(bpc) = dict
            .get::<u8>(BPC)
            .or_else(|| dict.get::<u8>(BITS_PER_COMPONENT))
        {
            return bpc;
        }
        if self
            .0
            .stream()
            .filters()
            .iter()
            .any(|f| matches!(f, Filter::CcittFaxDecode | Filter::Jbig2Decode))
        {
            1
        } else {
            8
        }
    }

    // These are hidden since clients are supposed to call get the
    // width/height from `LumaData` instead.
    #[doc(hidden)]
    pub fn width(&self) -> u32 {
        self.0.width()
    }

    #[doc(hidden)]
    pub fn height(&self) -> u32 {
        self.0.height()
    }
}

/// pdfrust: the size and placement of an image decoded by
/// [`RasterImage::decode_rgba8_premultiplied`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RgbaInfo {
    /// The width of the RGBA output in pixels: the larger of the colour and
    /// the alpha plane widths.
    pub width: u32,
    /// The height of the RGBA output in pixels.
    pub height: u32,
    /// The width of the colour plane (`ImageData::width`).
    pub color_width: u32,
    /// The height of the colour plane (`ImageData::height`).
    pub color_height: u32,
    /// The scale factors of the colour plane (`ImageData::scale_factors`).
    pub scale_factors: (f32, f32),
    /// Whether the image should be interpolated: that of the colour plane or
    /// that of the alpha plane.
    pub interpolate: bool,
}

impl RgbaInfo {
    /// The size of the output in bytes: `width * height * 4`.
    pub fn byte_len(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    /// The scale to apply to the `width x height` output so that it covers
    /// the image's unit square like the colour plane would:
    /// `scale_factors.0 * color_width / width` (same for y), in `f64`.
    pub fn scale(&self) -> (f64, f64) {
        (
            self.scale_factors.0 as f64 * self.color_width as f64 / self.width as f64,
            self.scale_factors.1 as f64 * self.color_height as f64 / self.height as f64,
        )
    }
}

impl CacheKey for RasterImage<'_> {
    fn cache_key(&self) -> u128 {
        self.0.cache_key()
    }
}

/// A type of image.
pub enum Image<'a, 'b> {
    /// A stencil image.
    Stencil(StencilImage<'a, 'b>),
    /// A normal raster image.
    Raster(RasterImage<'b>),
}

impl Image<'_, '_> {
    // These are hidden since clients are supposed to call get the
    // width/height from `LumaData/RgbData` instead.
    #[doc(hidden)]
    pub fn width(&self) -> u32 {
        match self {
            Image::Stencil(s) => s.width(),
            Image::Raster(r) => r.width(),
        }
    }

    // These are hidden since clients are supposed to call get the
    // width/height from `LumaData/RgbData` instead.
    #[doc(hidden)]
    pub fn height(&self) -> u32 {
        match self {
            Image::Stencil(s) => s.height(),
            Image::Raster(r) => r.height(),
        }
    }
}

impl CacheKey for Image<'_, '_> {
    fn cache_key(&self) -> u128 {
        match self {
            Image::Stencil(i) => i.cache_key(),
            Image::Raster(i) => i.cache_key(),
        }
    }
}

/// A structure holding 3-channel RGB data.
#[derive(Clone)]
pub struct RgbData {
    /// The actual data. It is guaranteed to have the length width * height * 3.
    pub data: Vec<u8>,
    /// The width.
    pub width: u32,
    /// The height.
    pub height: u32,
    /// Whether the image should be interpolated.
    pub interpolate: bool,
    /// Additional scaling factors to apply to the image.
    ///
    /// In most cases, those factors will just be 1.0, and you can
    /// ignore them. There are two situations in which they will not be equal
    /// to 1:
    /// 1) The PDF provided wrong metadata about the width/height of the image,
    ///    which needs to be corrected
    /// 2) A lower resolution of the image was requested, in which case it needs
    ///    to be scaled up so that it still covers the same area.
    ///
    /// The first number indicates the x scaling factor, the second number the
    /// y scaling factor.
    pub scale_factors: (f32, f32),
}

/// A structure holding 1-channel luma data.
#[derive(Clone)]
pub struct LumaData {
    /// The actual data. It is guaranteed to have the length width * height.
    pub data: Vec<u8>,
    /// The width.
    pub width: u32,
    /// The height.
    pub height: u32,
    /// Whether the image should be interpolated.
    pub interpolate: bool,
    /// Additional scaling factors to apply to the image.
    ///
    /// In most cases, those factors will just be 1.0, and you can
    /// ignore them. There are two situations in which they will not be equal
    /// to 1:
    /// 1) The PDF provided wrong metadata about the width/height of the image,
    ///    which needs to be corrected
    /// 2) A lower resolution of the image was requested, in which case it needs
    ///    to be scaled up so that it still covers the same area.
    ///
    /// The first number indicates the x scaling factor, the second number the
    /// y scaling factor.
    pub scale_factors: (f32, f32),
}

/// The color data of a raster image, either 3-channel RGB or 1-channel luma.
#[derive(Clone)]
pub enum ImageData {
    /// 3-channel RGB data.
    Rgb(RgbData),
    /// 1-channel grayscale data.
    Luma(LumaData),
}

impl ImageData {
    /// The width of the image.
    pub fn width(&self) -> u32 {
        match self {
            Self::Rgb(d) => d.width,
            Self::Luma(d) => d.width,
        }
    }

    /// The height of the image.
    pub fn height(&self) -> u32 {
        match self {
            Self::Rgb(d) => d.height,
            Self::Luma(d) => d.height,
        }
    }

    /// Whether the image should be interpolated.
    pub fn interpolate(&self) -> bool {
        match self {
            Self::Rgb(d) => d.interpolate,
            Self::Luma(d) => d.interpolate,
        }
    }

    /// The scaling factors of the image.
    pub fn scale_factors(&self) -> (f32, f32) {
        match self {
            Self::Rgb(d) => d.scale_factors,
            Self::Luma(d) => d.scale_factors,
        }
    }
}

/// A type of paint.
#[derive(Clone, Debug)]
pub enum Paint<'a> {
    /// A solid RGBA color.
    Color(Color),
    /// A PDF pattern.
    Pattern(Box<Pattern<'a>>),
}

impl CacheKey for Paint<'_> {
    fn cache_key(&self) -> u128 {
        match self {
            Paint::Color(c) => {
                // TODO: We should actually cache the color with color space etc., not just the
                // RGBA8 version.
                hash128(&c.to_rgba().to_rgba8())
            }
            Paint::Pattern(p) => p.cache_key(),
        }
    }
}

/// Properties for a painted drawing operation.
#[derive(Clone)]
pub struct DrawProps<'a> {
    /// The transform.
    pub transform: Affine,
    /// The paint.
    pub paint: Paint<'a>,
    /// The soft mask.
    pub soft_mask: Option<SoftMask<'a>>,
    /// The blend mode.
    pub blend_mode: BlendMode,
    /// pdfrust: rendering intent, alpha source, text knockout and overprint
    /// of the graphics state this was painted with (hayro's own rendering
    /// ignores them). For a solid colour `Color::overprint` holds the same
    /// overprint; for a pattern paint only this field has it.
    pub params: PaintParams,
}

/// pdfrust: a PDF rendering intent (`ri` operator, `/RI` in an ExtGState
/// or an image dictionary).
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum RenderingIntent {
    /// `/RelativeColorimetric` (the default, also for unknown names).
    #[default]
    RelativeColorimetric,
    /// `/AbsoluteColorimetric`.
    AbsoluteColorimetric,
    /// `/Perceptual`.
    Perceptual,
    /// `/Saturation`.
    Saturation,
}

impl RenderingIntent {
    /// The intent for a name (`RelativeColorimetric` for unknown names, as
    /// the specification asks).
    pub fn from_name(name: &[u8]) -> Self {
        match name {
            b"AbsoluteColorimetric" => Self::AbsoluteColorimetric,
            b"Perceptual" => Self::Perceptual,
            b"Saturation" => Self::Saturation,
            _ => Self::RelativeColorimetric,
        }
    }
}

/// pdfrust: graphics state parameters a paint operation was done with that
/// hayro's own rendering does not use (for colour-managed and print
/// consumers), see [`DrawProps::params`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaintParams {
    /// The rendering intent (`ri`, `/RI`).
    pub rendering_intent: RenderingIntent,
    /// pdfrust: the intent was set (an `ri` operator or `/RI`), not the
    /// default: an explicit `/RelativeColorimetric` can then be told from
    /// a graphics state that never named one.
    pub rendering_intent_explicit: bool,
    /// `/AIS`: the soft mask and alpha constants are shape, not opacity.
    pub alpha_is_shape: bool,
    /// `/TK`: text knockout (default `true`): the glyphs of one text object
    /// are composited as one group inside a knockout group.
    pub text_knockout: bool,
    /// Overprint of this paint (`/OP` for strokes, `/op` for fills, `/OPM`).
    pub overprint: crate::color::Overprint,
}

impl Default for PaintParams {
    fn default() -> Self {
        Self {
            rendering_intent: RenderingIntent::default(),
            rendering_intent_explicit: false,
            alpha_is_shape: false,
            text_knockout: true,
            overprint: crate::color::Overprint::default(),
        }
    }
}

/// pdfrust: the attributes of a transparency group (the `/Group` dictionary
/// of a form XObject, also of a soft mask's group), handed to
/// [`crate::Device::push_transparency_group_with`].
#[derive(Clone, Debug, Default)]
pub struct GroupAttributes {
    /// `/I`: the group is isolated (default `false`).
    pub isolated: bool,
    /// `/K`: the group is a knockout group (default `false`).
    pub knockout: bool,
    /// `/CS`: the group's blending colour space, if given and valid
    /// (`None`: inherited from the parent group / the page).
    pub color_space: Option<crate::color::ColorSpace>,
}

/// pdfrust: the annotation flags (`/F`), see [`AnnotationInfo`].
pub mod annotation_flags {
    /// `Invisible` (bit 1).
    pub const INVISIBLE: u32 = 1 << 0;
    /// `Hidden` (bit 2).
    pub const HIDDEN: u32 = 1 << 1;
    /// `Print` (bit 3).
    pub const PRINT: u32 = 1 << 2;
    /// `NoZoom` (bit 4).
    pub const NO_ZOOM: u32 = 1 << 3;
    /// `NoRotate` (bit 5).
    pub const NO_ROTATE: u32 = 1 << 4;
    /// `NoView` (bit 6).
    pub const NO_VIEW: u32 = 1 << 5;
    /// `ReadOnly` (bit 7).
    pub const READ_ONLY: u32 = 1 << 6;
    /// `Locked` (bit 8).
    pub const LOCKED: u32 = 1 << 7;
    /// `ToggleNoView` (bit 9).
    pub const TOGGLE_NO_VIEW: u32 = 1 << 8;
    /// `LockedContents` (bit 10).
    pub const LOCKED_CONTENTS: u32 = 1 << 9;
}

/// pdfrust: an annotation whose appearance is drawn, handed to
/// [`crate::Device::begin_annotation`].
///
/// `Hidden`, `NoView` / `Print` (by [`crate::InterpreterSettings::render_target`])
/// are applied by the interpreter (such annotations are not drawn at all).
/// `NoRotate` is applied too: the appearance is turned about `anchor` by the
/// page's `/Rotate`, so it stays upright on the rotated page. `NoZoom` is
/// applied with [`crate::InterpreterSettings::zoom`] (scale `1 / zoom` about
/// `anchor`); a device that renders one recording at many zoom levels should
/// instead scale what is drawn between `begin_annotation` and
/// `end_annotation` by `1 / zoom` about `anchor` (in device space: the
/// anchor mapped by the page transform) when `flags` has `NO_ZOOM`.
#[derive(Clone, Debug)]
pub struct AnnotationInfo {
    /// `/Subtype` (`Link`, `Highlight`, `Widget`, ...), empty if missing.
    pub subtype: String,
    /// `/F` (see [`annotation_flags`]).
    pub flags: u32,
    /// `/Rect`, normalized, in default user space.
    pub rect: kurbo::Rect,
    /// The upper-left corner of `rect` (the fixed point of `NoZoom` and
    /// `NoRotate`), in default user space.
    pub anchor: kurbo::Point,
    /// The appearance was made up by the interpreter (the annotation has
    /// no usable `/AP /N`).
    pub synthesized: bool,
}

/// Properties for an image drawing operation.
#[derive(Clone)]
pub struct ImageDrawProps<'a> {
    /// The transform.
    pub transform: Affine,
    /// The soft mask.
    pub soft_mask: Option<SoftMask<'a>>,
    /// The blend mode.
    pub blend_mode: BlendMode,
    /// pdfrust: the fill overprint parameters (`/op`, `/OPM`) the image is
    /// drawn with; hayro's own rendering ignores them.
    pub overprint: crate::color::Overprint,
    /// pdfrust: the rendering intent: the image dictionary's `/Intent`, or
    /// that of the graphics state.
    pub rendering_intent: RenderingIntent,
    /// pdfrust: the intent was named (`/Intent`, `ri`, `/RI`), see
    /// [`PaintParams::rendering_intent_explicit`].
    pub rendering_intent_explicit: bool,
    /// pdfrust: `/AIS` of the graphics state.
    pub alpha_is_shape: bool,
}

/// The draw mode.
#[derive(Clone, Debug)]
pub enum DrawMode {
    /// Draw using a fill.
    Fill(FillRule),
    /// Draw using a stroke.
    Stroke(StrokeProps),
    /// Draw using both fill and stroke.
    FillAndStroke(FillRule, StrokeProps),
    /// Invisible text (for text extraction but not visual rendering).
    Invisible,
}

/// Stroke properties.
#[derive(Clone, Debug)]
pub struct StrokeProps {
    /// The line width.
    pub line_width: f32,
    /// The line cap.
    pub line_cap: Cap,
    /// The line join.
    pub line_join: Join,
    /// The miter limit.
    pub miter_limit: f32,
    /// The dash array.
    pub dash_array: SmallVec<[f32; 4]>,
    /// The dash offset.
    pub dash_offset: f32,
}

impl Default for StrokeProps {
    fn default() -> Self {
        Self {
            line_width: 1.0,
            line_cap: Cap::Butt,
            line_join: Join::Miter,
            miter_limit: 10.0,
            dash_array: smallvec![],
            dash_offset: 0.0,
        }
    }
}

/// A fill rule.
#[derive(Clone, Debug, Copy, Hash, PartialEq, Eq)]
pub enum FillRule {
    /// Non-zero filling.
    NonZero,
    /// Even-odd filling.
    EvenOdd,
}

/// A blend mode.
#[derive(Clone, Debug, Copy, Hash, PartialEq, Eq, Default)]
pub enum BlendMode {
    /// Normal blend mode (default).
    #[default]
    Normal,
    /// Multiply blend mode.
    Multiply,
    /// Screen blend mode.
    Screen,
    /// Overlay blend mode.
    Overlay,
    /// Darken blend mode.
    Darken,
    /// Lighten blend mode.
    Lighten,
    /// `ColorDodge` blend mode.
    ColorDodge,
    /// `ColorBurn` blend mode.
    ColorBurn,
    /// `HardLight` blend mode.
    HardLight,
    /// `SoftLight` blend mode.
    SoftLight,
    /// Difference blend mode.
    Difference,
    /// Exclusion blend mode.
    Exclusion,
    /// Hue blend mode.
    Hue,
    /// Saturation blend mode.
    Saturation,
    /// Color blend mode.
    Color,
    /// Luminosity blend mode.
    Luminosity,
}
