//! PDF colors and color spaces.

mod cal_gray;
mod cal_rgb;
mod device_cmyk;
mod device_gray;
mod device_n;
mod device_rgb;
mod icc;
mod indexed;
mod lab;
mod pattern;
mod pdfrust_prepress;
mod separation;

pub use self::pdfrust_prepress::{ColorSpaceInfo, ImageComponents, Overprint};

use self::cal_gray::CalGray;
use self::cal_rgb::CalRgb;
use self::device_cmyk::DeviceCmyk;
use self::device_gray::DeviceGray;
use self::device_n::DeviceN;
use self::device_rgb::DeviceRgb;
use self::icc::ICCProfile;
use self::indexed::Indexed;
use self::lab::Lab;
use self::pattern::Pattern;
use self::separation::Separation;
use crate::cache::{Cache, CacheKey};
use crate::interpret::ActiveTransferFunction;
use hayro_syntax::object::Dict;
use hayro_syntax::object::Name;
use hayro_syntax::object::Object;
use hayro_syntax::object::Stream;
use hayro_syntax::object::dict::keys::*;
use smallvec::{SmallVec, smallvec};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

/// A storage for the components of colors.
pub type ColorComponents = SmallVec<[f32; 4]>;

#[derive(Clone)]
pub(super) struct U8Lookup<T>(Arc<OnceLock<Option<Box<[T; 256]>>>>);

impl<T> Default for U8Lookup<T> {
    fn default() -> Self {
        Self(Arc::new(OnceLock::new()))
    }
}

impl<T> std::fmt::Debug for U8Lookup<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("U8Lookup")
    }
}

impl<T> U8Lookup<T> {
    pub(super) fn get_or_init_with(
        &self,
        init: impl FnOnce(&[u8; 256]) -> Option<Box<[T; 256]>>,
    ) -> Option<&[T; 256]> {
        self.0
            .get_or_init(|| {
                let input: [u8; 256] = core::array::from_fn(|index| index as u8);
                init(&input)
            })
            .as_deref()
    }
}

impl U8Lookup<[u8; 3]> {
    pub(super) fn get_or_init(
        &self,
        convert: impl FnOnce(&[u8], &mut [u8]) -> Option<()>,
    ) -> Option<&[[u8; 3]; 256]> {
        self.get_or_init_with(|input| {
            let mut output = Box::new([[0; 3]; 256]);
            convert(input, output.as_flattened_mut())?;
            Some(output)
        })
    }
}

/// An RGB color with an alpha channel.
#[derive(Debug, Copy, Clone)]
pub struct AlphaColor {
    components: [f32; 4],
}

impl AlphaColor {
    /// A black color.
    pub const BLACK: Self = Self::new([0., 0., 0., 1.]);

    /// A transparent color.
    pub const TRANSPARENT: Self = Self::new([0., 0., 0., 0.]);

    /// A white color.
    pub const WHITE: Self = Self::new([1., 1., 1., 1.]);

    /// Create a new color from the given components.
    pub const fn new(components: [f32; 4]) -> Self {
        Self { components }
    }

    /// Create a new color from RGB8 values.
    pub const fn from_rgb8(r: u8, g: u8, b: u8) -> Self {
        let components = [u8_to_f32(r), u8_to_f32(g), u8_to_f32(b), 1.];
        Self::new(components)
    }

    /// Return the color as premulitplied RGBF32.
    pub fn premultiplied(&self) -> [f32; 4] {
        [
            self.components[0] * self.components[3],
            self.components[1] * self.components[3],
            self.components[2] * self.components[3],
            self.components[3],
        ]
    }

    /// Create a new color from RGBA8 values.
    pub const fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        let components = [u8_to_f32(r), u8_to_f32(g), u8_to_f32(b), u8_to_f32(a)];
        Self::new(components)
    }

    /// Return the color as RGBA8.
    pub fn to_rgba8(&self) -> [u8; 4] {
        [
            (self.components[0] * 255.0 + 0.5) as u8,
            (self.components[1] * 255.0 + 0.5) as u8,
            (self.components[2] * 255.0 + 0.5) as u8,
            (self.components[3] * 255.0 + 0.5) as u8,
        ]
    }

    /// Return the components of the color as RGBF32.
    pub fn components(&self) -> [f32; 4] {
        self.components
    }
}

const fn u8_to_f32(x: u8) -> f32 {
    x as f32 * (1.0 / 255.0)
}

#[derive(Debug, Clone)]
pub(crate) enum ColorSpaceType {
    DeviceCmyk(DeviceCmyk),
    DeviceGray(DeviceGray),
    DeviceRgb(DeviceRgb),
    Pattern(Pattern),
    Indexed(Indexed),
    ICCBased(ICCProfile),
    CalGray(CalGray),
    CalRgb(CalRgb),
    Lab(Lab),
    Separation(Separation),
    DeviceN(DeviceN),
}

impl ColorSpaceType {
    fn new(object: Object<'_>, cache: &Cache) -> Option<Self> {
        Self::new_inner(object, cache)
    }

    fn new_inner(object: Object<'_>, cache: &Cache) -> Option<Self> {
        if let Object::Name(name) = object {
            return Self::new_from_name(&name);
        } else if let Object::Array(color_array) = object {
            let mut iter = color_array.flex_iter();
            let name = iter.next::<Name<'_>>()?;

            match name.deref() {
                ICC_BASED => {
                    let icc_stream = iter.next::<Stream<'_>>()?;
                    let dict = icc_stream.dict();
                    let num_components = dict.get::<usize>(N)?;

                    return cache.get_or_insert_with(icc_stream.cache_key(), || {
                        if let Some(decoded) = icc_stream.decoded_data().ok().as_ref() {
                            ICCProfile::new(decoded, num_components)
                                .map(|icc| {
                                    // TODO: For SVG and PNG we can assume that the output color space is
                                    // sRGB. If we ever implement PDF-to-PDF, we probably want to
                                    // let the user pass the native color type and don't make this optimization
                                    // if it's not sRGB.
                                    if icc.is_srgb() {
                                        Self::DeviceRgb(DeviceRgb)
                                    } else {
                                        Self::ICCBased(icc)
                                    }
                                })
                                .or_else(|| {
                                    dict.get::<Object<'_>>(ALTERNATE)
                                        .and_then(|o| Self::new(o, cache))
                                })
                                .or_else(|| match dict.get::<u8>(N) {
                                    Some(1) => Some(Self::DeviceGray(DeviceGray)),
                                    Some(3) => Some(Self::DeviceRgb(DeviceRgb)),
                                    Some(4) => Some(Self::DeviceCmyk(DeviceCmyk)),
                                    _ => None,
                                })
                        } else {
                            None
                        }
                    });
                }
                CALCMYK => return Some(Self::DeviceCmyk(DeviceCmyk)),
                CALGRAY => {
                    let cal_dict = iter.next::<Dict<'_>>()?;
                    return Some(Self::CalGray(CalGray::new(&cal_dict)?));
                }
                CALRGB => {
                    let cal_dict = iter.next::<Dict<'_>>()?;
                    return Some(Self::CalRgb(CalRgb::new(&cal_dict)?));
                }
                DEVICE_RGB | RGB => return Some(Self::DeviceRgb(DeviceRgb)),
                DEVICE_GRAY | G => return Some(Self::DeviceGray(DeviceGray)),
                DEVICE_CMYK | CMYK => return Some(Self::DeviceCmyk(DeviceCmyk)),
                LAB => {
                    let lab_dict = iter.next::<Dict<'_>>()?;
                    return Some(Self::Lab(Lab::new(&lab_dict)?));
                }
                INDEXED | I => {
                    return Some(Self::Indexed(Indexed::new(&color_array, cache)?));
                }
                SEPARATION => {
                    return Some(Self::Separation(Separation::new(&color_array, cache)?));
                }
                DEVICE_N => {
                    return Some(Self::DeviceN(DeviceN::new(&color_array, cache)?));
                }
                PATTERN => {
                    let cs = iter
                        .next::<Object<'_>>()
                        .and_then(|o| ColorSpace::new(o, cache))
                        .unwrap_or(ColorSpace::device_rgb());
                    return Some(Self::Pattern(Pattern::new(cs)));
                }
                _ => {
                    return None;
                }
            }
        }

        None
    }

    fn new_from_name(name: &Name<'_>) -> Option<Self> {
        match name.deref() {
            DEVICE_RGB | RGB => Some(Self::DeviceRgb(DeviceRgb)),
            DEVICE_GRAY | G => Some(Self::DeviceGray(DeviceGray)),
            DEVICE_CMYK | CMYK => Some(Self::DeviceCmyk(DeviceCmyk)),
            CALCMYK => Some(Self::DeviceCmyk(DeviceCmyk)),
            PATTERN => Some(Self::Pattern(Pattern::new(ColorSpace::device_rgb()))),
            _ => None,
        }
    }
}

/// A PDF color space.
#[derive(Clone)]
pub struct ColorSpace(Repr);

/// pdfrust: the device colour spaces are stored inline instead of in an `Arc`,
/// so setting one (`g`, `rg`, `k`, `cs`, ...) neither allocates nor touches a
/// shared reference count. Behaviour is unchanged: [`ColorSpace::ty`] hands
/// out the same `ColorSpaceType` either way.
#[derive(Clone)]
enum Repr {
    DeviceGray,
    DeviceRgb,
    DeviceCmyk,
    Shared(Arc<ColorSpaceType>),
    /// pdfrust: a device space (selected by `g`/`rg`/`k`, a device space
    /// name, or an image's device space) rendered through another space: a
    /// `/DefaultGray`, `/DefaultRGB` or `/DefaultCMYK` resource, or the
    /// host's output intent profile for `DeviceCMYK`. `ty()` is that of the
    /// substitute (so conversions use it); `info()` still says which device
    /// space it is.
    Substituted(Arc<Substitute>),
    /// pdfrust: a colour space whose colours go through a transfer function
    /// (`/TR`, `/TR2`) on their way to RGB. `ty()` is that of the original
    /// space; only `to_rgba` applies the function.
    Transferred(Arc<Transferred>),
}

/// pdfrust: which device colour space a [`Repr::Substituted`] replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceSpace {
    Gray,
    Rgb,
    Cmyk,
}

struct Substitute {
    device: DeviceSpace,
    space: ColorSpace,
}

struct Transferred {
    base: ColorSpace,
    function: ActiveTransferFunction,
}

/// pdfrust: the spaces that stand in for the device colour spaces in one
/// content stream (`/DefaultGray`, `/DefaultRGB`, `/DefaultCMYK` of its
/// resources; for CMYK otherwise the host's output intent profile).
#[derive(Clone, Default)]
pub(crate) struct DeviceDefaults {
    pub(crate) gray: Option<ColorSpace>,
    pub(crate) rgb: Option<ColorSpace>,
    pub(crate) cmyk: Option<ColorSpace>,
}

impl DeviceDefaults {
    /// `cs`, or its substitute if it is a device space that has one.
    #[inline]
    pub(crate) fn apply(&self, cs: ColorSpace) -> ColorSpace {
        let substitute = match cs.0 {
            Repr::DeviceGray => &self.gray,
            Repr::DeviceRgb => &self.rgb,
            Repr::DeviceCmyk => &self.cmyk,
            _ => return cs,
        };
        match substitute {
            Some(s) => s.clone(),
            None => cs,
        }
    }

    #[inline]
    pub(crate) fn gray(&self) -> ColorSpace {
        self.gray.clone().unwrap_or(ColorSpace::device_gray())
    }

    #[inline]
    pub(crate) fn rgb(&self) -> ColorSpace {
        self.rgb.clone().unwrap_or(ColorSpace::device_rgb())
    }

    #[inline]
    pub(crate) fn cmyk(&self) -> ColorSpace {
        self.cmyk.clone().unwrap_or(ColorSpace::device_cmyk())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.gray.is_none() && self.rgb.is_none() && self.cmyk.is_none()
    }

    /// pdfrust: `cs` with its device spaces substituted, also nested ones:
    /// the base of an `Indexed` space and the alternate of a `Separation`
    /// or `DeviceN` space (8.6.5.6 applies to every device space a colour
    /// space selects). `None` when nothing is substituted.
    pub(crate) fn apply_nested(&self, cs: &ColorSpace) -> Option<ColorSpace> {
        if self.is_empty() {
            return None;
        }
        if matches!(cs.0, Repr::DeviceGray | Repr::DeviceRgb | Repr::DeviceCmyk) {
            let s = self.apply(cs.clone());
            return s.substitute_space().is_some().then_some(s);
        }
        let Repr::Shared(ty) = &cs.0 else {
            return None;
        };
        let ty = match &**ty {
            ColorSpaceType::Indexed(i) => ColorSpaceType::Indexed(i.with_base(self.apply_nested(i.base())?)),
            ColorSpaceType::Separation(s) => {
                ColorSpaceType::Separation(s.with_alternate(self.apply_nested(s.parts().0)?))
            }
            ColorSpaceType::DeviceN(d) => ColorSpaceType::DeviceN(d.with_alternate(self.apply_nested(d.parts().0)?)),
            _ => return None,
        };
        Some(ColorSpace::from_type(ty))
    }

    /// The output intent profile, if `cs` is a usable one.
    pub(crate) fn output_intent(cs: &ColorSpace) -> Option<ColorSpace> {
        match &cs.0 {
            Repr::Substituted(s) if s.device == DeviceSpace::Cmyk => Some(cs.clone()),
            _ => ColorSpace::substitute_cmyk(cs.clone()),
        }
    }
}

static DEVICE_GRAY_TYPE: ColorSpaceType = ColorSpaceType::DeviceGray(DeviceGray);
static DEVICE_RGB_TYPE: ColorSpaceType = ColorSpaceType::DeviceRgb(DeviceRgb);
static DEVICE_CMYK_TYPE: ColorSpaceType = ColorSpaceType::DeviceCmyk(DeviceCmyk);

// Same output as the derived `Debug` of the former `ColorSpace(Arc<ColorSpaceType>)`.
impl std::fmt::Debug for ColorSpace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ColorSpace").field(self.ty()).finish()
    }
}

impl ColorSpace {
    fn from_type(ty: ColorSpaceType) -> Self {
        Self(match ty {
            ColorSpaceType::DeviceGray(_) => Repr::DeviceGray,
            ColorSpaceType::DeviceRgb(_) => Repr::DeviceRgb,
            ColorSpaceType::DeviceCmyk(_) => Repr::DeviceCmyk,
            other => Repr::Shared(Arc::new(other)),
        })
    }

    #[inline]
    fn ty(&self) -> &ColorSpaceType {
        match &self.0 {
            Repr::DeviceGray => &DEVICE_GRAY_TYPE,
            Repr::DeviceRgb => &DEVICE_RGB_TYPE,
            Repr::DeviceCmyk => &DEVICE_CMYK_TYPE,
            Repr::Shared(ty) => ty,
            Repr::Substituted(s) => s.space.ty(),
            Repr::Transferred(t) => t.base.ty(),
        }
    }

    /// pdfrust: `device` rendered through `space`, if `space` can stand in
    /// for it (same number of components, not a pattern, indexed or
    /// special colour space, not that device space itself).
    fn substitute(device: DeviceSpace, space: ColorSpace) -> Option<Self> {
        let n = match device {
            DeviceSpace::Gray => 1,
            DeviceSpace::Rgb => 3,
            DeviceSpace::Cmyk => 4,
        };
        let same_device = matches!(
            (device, space.ty()),
            (DeviceSpace::Gray, ColorSpaceType::DeviceGray(_))
                | (DeviceSpace::Rgb, ColorSpaceType::DeviceRgb(_))
                | (DeviceSpace::Cmyk, ColorSpaceType::DeviceCmyk(_))
        );
        if same_device
            || space.num_components() != n
            || matches!(
                space.ty(),
                ColorSpaceType::Pattern(_)
                    | ColorSpaceType::Indexed(_)
                    | ColorSpaceType::Separation(_)
                    | ColorSpaceType::DeviceN(_)
            )
        {
            return None;
        }
        // A substitute of a substitute renders like the inner one.
        let space = match &space.0 {
            Repr::Substituted(s) => s.space.clone(),
            Repr::Transferred(t) => t.base.clone(),
            _ => space,
        };
        Some(Self(Repr::Substituted(Arc::new(Substitute { device, space }))))
    }

    /// pdfrust: `DefaultGray` resolution: `space` used for `DeviceGray`.
    pub(crate) fn substitute_gray(space: ColorSpace) -> Option<Self> {
        Self::substitute(DeviceSpace::Gray, space)
    }

    /// pdfrust: `DefaultRGB` resolution: `space` used for `DeviceRGB`.
    pub(crate) fn substitute_rgb(space: ColorSpace) -> Option<Self> {
        Self::substitute(DeviceSpace::Rgb, space)
    }

    /// pdfrust: `DefaultCMYK` resolution: `space` used for `DeviceCMYK`.
    pub(crate) fn substitute_cmyk(space: ColorSpace) -> Option<Self> {
        Self::substitute(DeviceSpace::Cmyk, space)
    }

    /// pdfrust: `DeviceCMYK` rendered through the given ICC profile (for
    /// example the document's `/OutputIntents` `/DestOutputProfile`) instead
    /// of the built-in SWOP-like profile. Pass the result as
    /// [`crate::InterpreterSettings::cmyk_profile`]. `None` if the data is
    /// not a usable 4-component ICC profile.
    ///
    /// The result still reports itself as `DeviceCMYK`
    /// ([`ColorSpace::info`]); [`ColorSpace::substitute_space`] gives the
    /// ICC space.
    pub fn device_cmyk_with_profile(icc: &[u8]) -> Option<Self> {
        let profile = ICCProfile::new(icc, 4)?;
        if profile.is_lab() {
            return None;
        }
        Self::substitute(DeviceSpace::Cmyk, Self::from_type(ColorSpaceType::ICCBased(profile)))
    }

    /// pdfrust: for a device colour space that is rendered through another
    /// space (a `/DefaultGray`, `/DefaultRGB` or `/DefaultCMYK` resource, or
    /// the output intent profile), that space. `None` otherwise.
    pub fn substitute_space(&self) -> Option<&ColorSpace> {
        match &self.0 {
            Repr::Substituted(s) => Some(&s.space),
            Repr::Transferred(t) => t.base.substitute_space(),
            _ => None,
        }
    }

    /// pdfrust: whether this space or a space nested in it (`Indexed` base,
    /// `Separation` / `DeviceN` alternate) is rendered through a
    /// `/Default*` substitute or the output intent profile.
    pub fn has_substitute(&self) -> bool {
        if self.substitute_space().is_some() {
            return true;
        }
        match self.ty() {
            ColorSpaceType::Indexed(i) => i.base().has_substitute(),
            ColorSpaceType::Separation(s) => s.parts().0.has_substitute(),
            ColorSpaceType::DeviceN(d) => d.parts().0.has_substitute(),
            _ => false,
        }
    }

    /// pdfrust: the transfer function (`/TR`, `/TR2`) the colours of this
    /// space go through on their way to RGB ([`ColorSpace::to_rgba`],
    /// [`Color::to_rgba`] apply it). Only colours of paint operations carry
    /// one; the components and [`ColorSpace::info`] are those of the
    /// original space, so separation consumers apply it to colorant values
    /// themselves if they want to.
    pub fn transfer_function(&self) -> Option<&ActiveTransferFunction> {
        match &self.0 {
            Repr::Transferred(t) => Some(&t.function),
            _ => None,
        }
    }

    /// pdfrust: this colour space without a transfer function.
    pub fn without_transfer_function(&self) -> ColorSpace {
        match &self.0 {
            Repr::Transferred(t) => t.base.clone(),
            _ => self.clone(),
        }
    }

    pub(crate) fn with_transfer_function(&self, function: ActiveTransferFunction) -> Self {
        Self(Repr::Transferred(Arc::new(Transferred {
            base: self.without_transfer_function(),
            function,
        })))
    }

    /// pdfrust: which device space a substituted space stands for.
    fn substituted_device(&self) -> Option<DeviceSpace> {
        match &self.0 {
            Repr::Substituted(s) => Some(s.device),
            Repr::Transferred(t) => t.base.substituted_device(),
            _ => None,
        }
    }

    /// Create a new color space from the given object.
    pub(crate) fn new(object: Object<'_>, cache: &Cache) -> Option<Self> {
        Some(Self::from_type(ColorSpaceType::new(object, cache)?))
    }

    /// Create a new color space from the name.
    pub(crate) fn new_from_name(name: &Name<'_>) -> Option<Self> {
        ColorSpaceType::new_from_name(name).map(Self::from_type)
    }

    /// Return the device gray color space.
    pub(crate) fn device_gray() -> Self {
        Self(Repr::DeviceGray)
    }

    /// Return the device RGB color space.
    pub(crate) fn device_rgb() -> Self {
        Self(Repr::DeviceRgb)
    }

    /// Return the device CMYK color space.
    pub(crate) fn device_cmyk() -> Self {
        Self(Repr::DeviceCmyk)
    }

    /// Return the pattern color space.
    pub(crate) fn pattern() -> Self {
        Self(Repr::Shared(Arc::new(ColorSpaceType::Pattern(Pattern::new(
            Self::device_gray(),
        )))))
    }

    pub(crate) fn pattern_cs(&self) -> Option<Self> {
        match self.ty() {
            ColorSpaceType::Pattern(pattern) => Some(pattern.color_space()),
            _ => None,
        }
    }

    /// Return `true` if the current color space is the pattern color space.
    pub(crate) fn is_pattern(&self) -> bool {
        matches!(self.ty(), ColorSpaceType::Pattern(_))
    }

    /// Return `true` if the current color space is an indexed color space.
    pub(crate) fn is_indexed(&self) -> bool {
        matches!(self.ty(), ColorSpaceType::Indexed(_))
    }

    pub(crate) fn indexed_hival(&self) -> Option<u8> {
        match self.ty() {
            ColorSpaceType::Indexed(indexed) => Some(indexed.hival()),
            ColorSpaceType::Pattern(pattern) => pattern.color_space().indexed_hival(),
            _ => None,
        }
    }

    /// Get the default decode array for the color space.
    pub(crate) fn default_decode_arr(&self, n: f32) -> SmallVec<[(f32, f32); 4]> {
        match self.ty() {
            ColorSpaceType::DeviceCmyk(_) => {
                smallvec![(0.0, 1.0), (0.0, 1.0), (0.0, 1.0), (0.0, 1.0)]
            }
            ColorSpaceType::DeviceGray(_) => smallvec![(0.0, 1.0)],
            ColorSpaceType::DeviceRgb(_) => smallvec![(0.0, 1.0), (0.0, 1.0), (0.0, 1.0)],
            ColorSpaceType::ICCBased(i) => smallvec![(0.0, 1.0); i.number_components()],
            ColorSpaceType::CalGray(_) => smallvec![(0.0, 1.0)],
            ColorSpaceType::CalRgb(_) => smallvec![(0.0, 1.0), (0.0, 1.0), (0.0, 1.0)],
            ColorSpaceType::Lab(l) => smallvec![
                (0.0, 100.0),
                (l.range[0], l.range[1]),
                (l.range[2], l.range[3]),
            ],
            ColorSpaceType::Indexed(_) => smallvec![(0.0, 2.0_f32.powf(n) - 1.0)],
            ColorSpaceType::Separation(_) => smallvec![(0.0, 1.0)],
            ColorSpaceType::DeviceN(d) => smallvec![(0.0, 1.0); d.num_components as usize],
            // Not a valid image color space.
            ColorSpaceType::Pattern(_) => smallvec![(0.0, 1.0)],
        }
    }

    pub(crate) fn inverted_default_decode_arr(&self, n: f32) -> SmallVec<[(f32, f32); 4]> {
        self.default_decode_arr(n)
            .iter()
            .map(|(min, max)| (*max, *min))
            .collect()
    }

    pub(crate) fn component_ranges(&self) -> SmallVec<[(f32, f32); 4]> {
        match self.ty() {
            ColorSpaceType::DeviceCmyk(_) => smallvec![(0.0, 1.0); 4],
            ColorSpaceType::DeviceGray(_) => smallvec![(0.0, 1.0)],
            ColorSpaceType::DeviceRgb(_) => smallvec![(0.0, 1.0); 3],
            ColorSpaceType::ICCBased(i) => smallvec![(0.0, 1.0); i.number_components()],
            ColorSpaceType::CalGray(_) => smallvec![(0.0, 1.0)],
            ColorSpaceType::CalRgb(_) => smallvec![(0.0, 1.0); 3],
            ColorSpaceType::Lab(_) => {
                smallvec![(0.0, 100.0), (-128.0, 127.0), (-128.0, 127.0)]
            }
            ColorSpaceType::Indexed(i) => smallvec![(0.0, i.hival() as f32)],
            ColorSpaceType::Separation(_) => smallvec![(0.0, 1.0)],
            ColorSpaceType::Pattern(pattern) => pattern.color_space().component_ranges(),
            ColorSpaceType::DeviceN(d) => smallvec![(0.0, 1.0); d.num_components as usize],
        }
    }

    pub(crate) fn convert_values(&self, input: &[f32], output: &mut [u8]) -> Option<()> {
        let converted = self.encode_values(input);
        self.convert(&converted, output)
    }

    pub(crate) fn encode_values(&self, input: &[f32]) -> SmallVec<[u8; 4]> {
        let num_components = self.num_components() as usize;

        // Make sure output always has the expected size, even for invalid
        // conversions.
        let mut input = ColorComponents::from_slice(&input[..input.len().min(num_components)]);
        if input.len() < num_components {
            input.extend_from_slice(&self.initial_color()[input.len()..]);
        }

        if let Some(hival) = self.indexed_hival() {
            return input
                .iter()
                .map(|value| (*value + 0.5).clamp(0.0, hival as f32) as u8)
                .collect();
        }

        let ranges = match self.ty() {
            ColorSpaceType::ICCBased(icc) if icc.is_lab() => {
                smallvec![(0.0, 100.0), (-128.0, 127.0), (-128.0, 127.0)]
            }
            _ => self.component_ranges(),
        };
        encode_components(&input, &ranges)
    }

    /// Get the initial color of the color space.
    pub(crate) fn initial_color(&self) -> ColorComponents {
        match self.ty() {
            ColorSpaceType::DeviceCmyk(_) => smallvec![0.0, 0.0, 0.0, 1.0],
            ColorSpaceType::DeviceGray(_) => smallvec![0.0],
            ColorSpaceType::DeviceRgb(_) => smallvec![0.0, 0.0, 0.0],
            ColorSpaceType::ICCBased(icc) => match icc.number_components() {
                1 => smallvec![0.0],
                3 => smallvec![0.0, 0.0, 0.0],
                4 => smallvec![0.0, 0.0, 0.0, 1.0],
                _ => unreachable!(),
            },
            ColorSpaceType::CalGray(_) => smallvec![0.0],
            ColorSpaceType::CalRgb(_) => smallvec![0.0, 0.0, 0.0],
            ColorSpaceType::Lab(_) => smallvec![0.0, 0.0, 0.0],
            ColorSpaceType::Indexed(_) => smallvec![0.0],
            ColorSpaceType::Separation(_) => smallvec![1.0],
            ColorSpaceType::Pattern(pattern) => pattern.initial_color(),
            ColorSpaceType::DeviceN(d) => smallvec![1.0; d.num_components as usize],
        }
    }

    /// Get the number of components of the color space.
    pub fn num_components(&self) -> u8 {
        match self.ty() {
            ColorSpaceType::DeviceCmyk(_) => 4,
            ColorSpaceType::DeviceGray(_) => 1,
            ColorSpaceType::DeviceRgb(_) => 3,
            ColorSpaceType::ICCBased(icc) => icc.number_components() as u8,
            ColorSpaceType::CalGray(_) => 1,
            ColorSpaceType::CalRgb(_) => 3,
            ColorSpaceType::Lab(_) => 3,
            ColorSpaceType::Indexed(_) => 1,
            ColorSpaceType::Separation(_) => 1,
            ColorSpaceType::Pattern(pattern) => pattern.num_components(),
            ColorSpaceType::DeviceN(d) => d.num_components,
        }
    }

    /// Turn the given component values and opacity into an RGBA color.
    #[inline]
    pub fn to_rgba(&self, c: &[f32], opacity: f32) -> AlphaColor {
        if let Repr::Transferred(t) = &self.0 {
            return t.function.apply(&t.base.to_rgba(c, opacity));
        }
        let alpha = f32_to_u8(opacity);

        match self.ty() {
            ColorSpaceType::DeviceGray(_) => {
                let gray = c.first().copied().map(f32_to_u8).unwrap_or(0);
                AlphaColor::from_rgba8(gray, gray, gray, alpha)
            }
            ColorSpaceType::DeviceRgb(_) => AlphaColor::from_rgba8(
                c.first().copied().map(f32_to_u8).unwrap_or(0),
                c.get(1).copied().map(f32_to_u8).unwrap_or(0),
                c.get(2).copied().map(f32_to_u8).unwrap_or(0),
                alpha,
            ),
            ColorSpaceType::DeviceCmyk(device_cmyk) if c.len() == 4 => {
                let input = [
                    f32_to_u8(c[0]),
                    f32_to_u8(c[1]),
                    f32_to_u8(c[2]),
                    f32_to_u8(c[3]),
                ];
                let mut output = [0; 3];

                if device_cmyk.convert(&input, &mut output).is_some() {
                    AlphaColor::from_rgba8(output[0], output[1], output[2], alpha)
                } else {
                    AlphaColor::BLACK
                }
            }
            _ => self.to_alpha_color(c, opacity).unwrap_or(AlphaColor::BLACK),
        }
    }

    /// pdfrust: like [`Self::to_rgba`], with the given rendering intent
    /// (the graphics state's `ri` / `/RI`, [`crate::PaintParams`], or an
    /// image's `/Intent`) applied where an ICC profile does the
    /// conversion: `ICCBased` spaces, `DeviceCMYK` (built-in profile, output
    /// intent profile or a `/DefaultCMYK` ICC space) and device spaces
    /// replaced by an ICC `/Default*`. Other spaces (and spaces nested in
    /// Indexed / Separation / DeviceN) convert as `to_rgba` does.
    pub fn to_rgba_with_intent(&self, c: &[f32], opacity: f32, intent: crate::RenderingIntent) -> AlphaColor {
        if let Repr::Transferred(t) = &self.0 {
            return t.function.apply(&t.base.to_rgba_with_intent(c, opacity, intent));
        }
        let profile = match self.ty() {
            ColorSpaceType::ICCBased(icc) => Some(icc),
            ColorSpaceType::DeviceCmyk(_) if c.len() == 4 => Some(device_cmyk::builtin_cmyk_profile()),
            _ => None,
        };
        if let Some(profile) = profile {
            let input = self.encode_values(c);
            let mut output = [0; 3];
            if profile.convert_with_intent(&input, &mut output, intent).is_some() {
                return AlphaColor::from_rgba8(output[0], output[1], output[2], f32_to_u8(opacity));
            }
        }
        self.to_rgba(c, opacity)
    }

    /// pdfrust: convert 8-bit colour components to RGB8 using an explicit
    /// rendering intent when this space is backed by an ICC profile
    /// (`ICCBased`, `DeviceCMYK`, or a device space substituted by an ICC
    /// output intent / `/Default*`). Returns `None` if no ICC intent table
    /// applies (callers then fall back to [`ToRgb::convert`]).
    pub(crate) fn convert_with_intent(
        &self,
        input: &[u8],
        output: &mut [u8],
        intent: crate::RenderingIntent,
    ) -> Option<()> {
        match self.ty() {
            ColorSpaceType::ICCBased(icc) => icc.convert_with_intent(input, output, intent),
            ColorSpaceType::DeviceCmyk(_) => {
                device_cmyk::builtin_cmyk_profile().convert_with_intent(input, output, intent)
            }
            _ => None,
        }
    }

    fn to_alpha_color(&self, input: &[f32], mut opacity: f32) -> Option<AlphaColor> {
        let mut output = [0; 3];
        self.convert_values(input, &mut output)?;

        // For separation color spaces:
        // "The special colourant name None shall not produce any visible output.
        // Painting operations in a Separation space with this colourant name
        // shall have no effect on the current page."
        if self.is_none() {
            opacity = 0.0;
        }

        Some(AlphaColor::from_rgba8(
            output[0],
            output[1],
            output[2],
            (opacity * 255.0 + 0.5) as u8,
        ))
    }
}

impl ToRgb for ColorSpace {
    fn convert(&self, input: &[u8], output: &mut [u8]) -> Option<()> {
        match self.ty() {
            ColorSpaceType::DeviceCmyk(i) => i.convert(input, output),
            ColorSpaceType::DeviceGray(i) => i.convert(input, output),
            ColorSpaceType::DeviceRgb(i) => i.convert(input, output),
            ColorSpaceType::Pattern(i) => i.convert(input, output),
            ColorSpaceType::Indexed(i) => i.convert(input, output),
            ColorSpaceType::ICCBased(i) => i.convert(input, output),
            ColorSpaceType::CalGray(i) => i.convert(input, output),
            ColorSpaceType::CalRgb(i) => i.convert(input, output),
            ColorSpaceType::Lab(i) => i.convert(input, output),
            ColorSpaceType::Separation(i) => i.convert(input, output),
            ColorSpaceType::DeviceN(i) => i.convert(input, output),
        }
    }

    fn convert_in_place(&self, input: &mut [u8]) -> Option<()> {
        match self.ty() {
            ColorSpaceType::DeviceCmyk(i) => i.convert_in_place(input),
            ColorSpaceType::DeviceGray(i) => i.convert_in_place(input),
            ColorSpaceType::DeviceRgb(i) => i.convert_in_place(input),
            ColorSpaceType::Pattern(i) => i.convert_in_place(input),
            ColorSpaceType::Indexed(i) => i.convert_in_place(input),
            ColorSpaceType::ICCBased(i) => i.convert_in_place(input),
            ColorSpaceType::CalGray(i) => i.convert_in_place(input),
            ColorSpaceType::CalRgb(i) => i.convert_in_place(input),
            ColorSpaceType::Lab(i) => i.convert_in_place(input),
            ColorSpaceType::Separation(i) => i.convert_in_place(input),
            ColorSpaceType::DeviceN(i) => i.convert_in_place(input),
        }
    }

    fn is_none(&self) -> bool {
        match self.ty() {
            ColorSpaceType::Separation(s) => s.is_none(),
            ColorSpaceType::DeviceN(d) => d.is_none(),
            _ => false,
        }
    }
}

impl ToLuma for ColorSpace {
    fn to_luma(&self, input: &mut [u8]) -> Option<()> {
        match self.ty() {
            ColorSpaceType::DeviceGray(i) => i.to_luma(input),
            ColorSpaceType::Pattern(i) => i.to_luma(input),
            ColorSpaceType::Indexed(i) => i.to_luma(input),
            ColorSpaceType::ICCBased(i) => i.to_luma(input),
            ColorSpaceType::CalGray(i) => i.to_luma(input),
            ColorSpaceType::DeviceCmyk(_)
            | ColorSpaceType::DeviceRgb(_)
            | ColorSpaceType::CalRgb(_)
            | ColorSpaceType::Lab(_)
            | ColorSpaceType::Separation(_)
            | ColorSpaceType::DeviceN(_) => None,
        }
    }
}

#[inline(always)]
fn f32_to_u8(val: f32) -> u8 {
    (val * 255.0 + 0.5) as u8
}

#[derive(Debug, Clone)]
/// A color.
pub struct Color {
    color_space: ColorSpace,
    components: ColorComponents,
    opacity: f32,
    /// pdfrust: the overprint parameters it was painted with (print
    /// tools only; the RGB rendering ignores overprint).
    overprint: Overprint,
}

impl Color {
    pub(crate) fn new(color_space: ColorSpace, components: ColorComponents, opacity: f32) -> Self {
        Self {
            color_space,
            components,
            opacity,
            overprint: Overprint::default(),
        }
    }

    /// pdfrust: with these overprint parameters.
    pub(crate) fn with_overprint(mut self, overprint: Overprint) -> Self {
        self.overprint = overprint;
        self
    }

    /// pdfrust: the overprint parameters of the graphics state this colour
    /// was painted with (`/OP` or `/op`, and `/OPM`). hayro's own rendering
    /// ignores them.
    pub fn overprint(&self) -> Overprint {
        self.overprint
    }

    /// pdfrust: the opacity (fill or stroke alpha) of the colour.
    pub fn opacity(&self) -> f32 {
        self.opacity
    }

    /// pdfrust: with this transfer function applied on the way to RGB.
    pub(crate) fn with_transfer_function(mut self, function: ActiveTransferFunction) -> Self {
        self.color_space = self.color_space.with_transfer_function(function);
        self
    }

    /// pdfrust: the transfer function of the graphics state this colour was
    /// painted with, if any ([`to_rgba`](Self::to_rgba) applies it; the
    /// colour space and components stay the original ones).
    pub fn transfer_function(&self) -> Option<&ActiveTransferFunction> {
        self.color_space.transfer_function()
    }

    /// Return the color space of the color.
    ///
    /// pdfrust: this is the colour's own space also when a transfer
    /// function is active (upstream replaced it by `DeviceRGB`); see
    /// [`Color::transfer_function`].
    pub fn color_space(&self) -> &ColorSpace {
        &self.color_space
    }

    /// Return the components of the color, in its color space.
    ///
    /// These are the values given in the PDF, for example the operands of `scn`,
    /// so in invalid files there can be fewer or more of them than the color space
    /// has components.
    pub fn components(&self) -> &[f32] {
        &self.components
    }

    /// Return the color as an RGBA color.
    #[inline]
    pub fn to_rgba(&self) -> AlphaColor {
        self.color_space.to_rgba(&self.components, self.opacity)
    }

    /// pdfrust: [`Self::to_rgba`] with a rendering intent, see
    /// [`ColorSpace::to_rgba_with_intent`].
    pub fn to_rgba_with_intent(&self, intent: crate::RenderingIntent) -> AlphaColor {
        self.color_space.to_rgba_with_intent(&self.components, self.opacity, intent)
    }

    /// Create a color from RGBA.
    #[inline]
    pub fn from_rgba(rgba: AlphaColor) -> Self {
        let c = rgba.components();
        Self {
            color_space: ColorSpace::device_rgb(),
            components: smallvec![c[0], c[1], c[2]],
            opacity: c[3],
            overprint: Overprint::default(),
        }
    }
}

pub(crate) trait ToRgb {
    fn convert(&self, input: &[u8], output: &mut [u8]) -> Option<()>;
    fn convert_in_place(&self, _input: &mut [u8]) -> Option<()> {
        None
    }
    fn is_none(&self) -> bool {
        false
    }
}

pub(crate) trait ToLuma {
    fn to_luma(&self, input: &mut [u8]) -> Option<()>;
}

#[inline]
fn encode_components(input: &[f32], ranges: &[(f32, f32)]) -> SmallVec<[u8; 4]> {
    input
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let (min, max) = ranges[index % ranges.len()];
            (((*value - min) / (max - min)) * 255.0 + 0.5) as u8
        })
        .collect()
}
