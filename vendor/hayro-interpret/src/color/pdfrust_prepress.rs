//! pdfrust: read access to colour spaces for print-production tools (output
//! preview, separations, document info). Nothing here is used while pages
//! are rendered; hayro itself still converts every colour to RGB.

use super::{ColorSpace, ColorSpaceType};
use smallvec::SmallVec;
use std::sync::Arc;

/// What a [`ColorSpace`] is.
#[derive(Debug, Clone)]
pub enum ColorSpaceInfo {
    /// `DeviceGray`.
    DeviceGray,
    /// `DeviceRGB` (also an `ICCBased` sRGB profile, which hayro replaces by
    /// `DeviceRGB`).
    DeviceRgb,
    /// `DeviceCMYK` (also `CalCMYK`).
    DeviceCmyk,
    /// `ICCBased` with this many components; `lab` for a Lab profile.
    IccBased {
        /// 1, 3 or 4.
        components: u8,
        /// The profile's data colour space is Lab.
        lab: bool,
    },
    /// `CalGray`.
    CalGray,
    /// `CalRGB`.
    CalRgb,
    /// `Lab`.
    Lab,
    /// `Indexed` over `base`.
    Indexed {
        /// The base colour space.
        base: ColorSpace,
        /// The highest index.
        hival: u8,
    },
    /// `Separation` of one colorant.
    Separation {
        /// The colorant name (`All` and `None` included).
        name: Arc<str>,
        /// The alternate colour space.
        alternate: ColorSpace,
    },
    /// `DeviceN` (also `NChannel`).
    DeviceN {
        /// The colorant names, one per component.
        names: Arc<[Arc<str>]>,
        /// The alternate colour space.
        alternate: ColorSpace,
    },
    /// `Pattern`, with the colour space of uncoloured patterns.
    Pattern {
        /// The underlying colour space.
        underlying: ColorSpace,
    },
}

impl ColorSpace {
    /// pdfrust: what this colour space is.
    ///
    /// A device space rendered through a `/Default*` resource or the output
    /// intent profile is still reported as that device space (see
    /// [`ColorSpace::substitute_space`]); a transfer function does not
    /// change what a space is (see [`ColorSpace::transfer_function`]).
    pub fn info(&self) -> ColorSpaceInfo {
        match self.substituted_device() {
            Some(super::DeviceSpace::Gray) => return ColorSpaceInfo::DeviceGray,
            Some(super::DeviceSpace::Rgb) => return ColorSpaceInfo::DeviceRgb,
            Some(super::DeviceSpace::Cmyk) => return ColorSpaceInfo::DeviceCmyk,
            None => {}
        }
        match self.ty() {
            ColorSpaceType::DeviceGray(_) => ColorSpaceInfo::DeviceGray,
            ColorSpaceType::DeviceRgb(_) => ColorSpaceInfo::DeviceRgb,
            ColorSpaceType::DeviceCmyk(_) => ColorSpaceInfo::DeviceCmyk,
            ColorSpaceType::ICCBased(icc) => ColorSpaceInfo::IccBased {
                components: icc.number_components() as u8,
                lab: icc.is_lab(),
            },
            ColorSpaceType::CalGray(_) => ColorSpaceInfo::CalGray,
            ColorSpaceType::CalRgb(_) => ColorSpaceInfo::CalRgb,
            ColorSpaceType::Lab(_) => ColorSpaceInfo::Lab,
            ColorSpaceType::Indexed(i) => ColorSpaceInfo::Indexed {
                base: i.parts(0).0.clone(),
                hival: i.hival(),
            },
            ColorSpaceType::Separation(s) => ColorSpaceInfo::Separation {
                name: s.name.clone(),
                alternate: s.parts().0.clone(),
            },
            ColorSpaceType::DeviceN(d) => ColorSpaceInfo::DeviceN {
                names: d.names.clone(),
                alternate: d.parts().0.clone(),
            },
            ColorSpaceType::Pattern(p) => ColorSpaceInfo::Pattern {
                underlying: p.color_space(),
            },
        }
    }

    /// pdfrust: the entry `index` of an `Indexed` space: its base space and
    /// the base components (0..1 over the base's component ranges, so Lab
    /// components are normalized too). `None` for any other space.
    pub fn indexed_entry(&self, index: u8) -> Option<(ColorSpace, SmallVec<[f32; 4]>)> {
        let ColorSpaceType::Indexed(i) = self.ty() else {
            return None;
        };
        let (base, values) = i.parts(index);
        Some((base.clone(), values.iter().map(|v| *v as f32 / 255.0).collect()))
    }

    /// pdfrust: the components of the alternate space for the tints `input`
    /// of a `Separation` or `DeviceN` space (its tint transform), with that
    /// space. `None` for any other space or when the function fails.
    pub fn tint_to_alternate(&self, input: &[f32]) -> Option<(ColorSpace, SmallVec<[f32; 8]>)> {
        let (alt, f) = match self.ty() {
            ColorSpaceType::Separation(s) => s.parts(),
            ColorSpaceType::DeviceN(d) => d.parts(),
            _ => return None,
        };
        let mut out: SmallVec<[f32; 8]> = SmallVec::from_elem(0.0, f.num_outputs());
        f.eval(input, &mut out)?;
        Some((alt.clone(), out))
    }

    /// pdfrust: the components, normalized to 0..1 over the space's
    /// component ranges (what images decode to), of the given values.
    pub fn normalize(&self, input: &[f32]) -> SmallVec<[f32; 8]> {
        let ranges = self.component_ranges();
        input
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let (lo, hi) = ranges[i % ranges.len().max(1)];
                if hi > lo { ((v - lo) / (hi - lo)).clamp(0.0, 1.0) } else { 0.0 }
            })
            .collect()
    }

    /// pdfrust: the RGB (0..1) hayro shows for the given components.
    pub fn to_rgb(&self, components: &[f32]) -> [f32; 3] {
        let c = self.to_rgba(components, 1.0).components();
        [c[0], c[1], c[2]]
    }

    /// pdfrust: convert pixels of 8-bit components (normalized over the
    /// component ranges, or indices of an `Indexed` space, as
    /// [`ImageComponents`] holds them) to RGB8, the way hayro converts images.
    pub fn convert_u8_to_rgb(&self, input: &[u8], output: &mut [u8]) -> Option<()> {
        use super::ToRgb;
        self.convert(input, output)
    }

    /// pdfrust: `DeviceGray`.
    pub fn new_device_gray() -> Self {
        Self::device_gray()
    }

    /// pdfrust: `DeviceRGB`.
    pub fn new_device_rgb() -> Self {
        Self::device_rgb()
    }

    /// pdfrust: `DeviceCMYK`.
    pub fn new_device_cmyk() -> Self {
        Self::device_cmyk()
    }
}

/// pdfrust: the samples of an image in its own colour space, before any
/// conversion to RGB (see `RasterImage::decode_components`).
#[derive(Clone)]
pub struct ImageComponents {
    /// `components` bytes per pixel, row by row: each component normalized
    /// to 0..255 over the colour space's component ranges (`/Decode`
    /// applied, YCCK converted to CMYK), or the index for `Indexed`.
    pub data: Vec<u8>,
    /// Bytes per pixel.
    pub components: usize,
    /// Size of `data` in pixels.
    pub width: u32,
    /// Size of `data` in pixels.
    pub height: u32,
    /// The colour space of the samples.
    pub color_space: ColorSpace,
    /// The soft mask (or mask) as alpha, `(data, width, height)`; it may
    /// have another size than the samples (it covers the same unit square).
    pub alpha: Option<(Vec<u8>, u32, u32)>,
    /// The samples are a reduced image (the DC coefficients of a JPEG, one
    /// sample per 8x8 block, the block's mean), not the full image.
    pub reduced: bool,
}

/// pdfrust: the overprint parameters of the graphics state a colour was
/// painted with (`/OP`, `/op`, `/OPM`), see [`super::Color::overprint`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Overprint {
    /// Overprint is on for this paint (`/OP` for strokes, `/op` for fills).
    pub on: bool,
    /// Overprint mode 1 (`/OPM 1`).
    pub nonzero_mode: bool,
}
