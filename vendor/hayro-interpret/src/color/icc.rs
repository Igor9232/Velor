use super::{ToLuma, ToRgb};
use moxcms::{
    BarycentricWeightScale, ColorProfile, DataColorSpace, InPlaceTransformExecutor,
    InterpolationMethod, Layout, RenderingIntent, ToneReprCurve, Transform8BitExecutor,
    TransformOptions,
};
use std::fmt::{Debug, Formatter};
use std::sync::{Arc, LazyLock, OnceLock};

struct ICCColorRepr {
    number_components: usize,
    is_srgb: bool,
    is_lab: bool,
    /// pdfrust: whether the default transform uses RelativeColorimetric
    /// (true: Adobe-compatible BPC applies) vs Perceptual fallback (false).
    default_uses_bpc: bool,
    src_layout: Layout,
    /// The default transform. pdfrust: built on first use; when
    /// `default_uses_bpc` it is the RelativeColorimetric transform with
    /// black point compensation (`by_intent[1]`).
    transform_u8: OnceLock<Option<Arc<Transform8BitExecutor>>>,
    /// The in-place RGB transform to plain sRGB (no black point compensation).
    transform_in_place_u8: Option<Arc<dyn InPlaceTransformExecutor<u8> + Send + Sync>>,
    /// pdfrust: the in-place RGB transform with black point compensation
    /// (`None` when the profile's black point is already near zero).
    in_place_bpc: OnceLock<Option<Arc<dyn InPlaceTransformExecutor<u8> + Send + Sync>>>,
    transform_in_place_luma_u8: Option<Arc<dyn InPlaceTransformExecutor<u8> + Send + Sync>>,
    /// pdfrust: the source profile (kept for intent transforms, BPC black
    /// point detection, and AbsoluteColorimetric media white point).
    profile: Arc<ColorProfile>,
    /// pdfrust: transforms by intent: perceptual, RelativeColorimetric
    /// (with black point compensation), saturation; the fourth is unused.
    by_intent: [OnceLock<Option<Arc<Transform8BitExecutor>>>; 4],
    /// pdfrust: RelativeColorimetric to plain sRGB, without black point
    /// compensation (AbsoluteColorimetric, and the default when the black
    /// point is near zero).
    plain_rel: OnceLock<Option<Arc<Transform8BitExecutor>>>,
    /// pdfrust: the source black point as linear luminance (CIE Y, 0..1) for
    /// Adobe black point compensation (`None` when it is already near zero).
    bp_y: OnceLock<Option<f32>>,
    /// pdfrust: 3x3 linear-sRGB media white-point matrix for
    /// AbsoluteColorimetric (`None` when `wtpt` is D50).
    abs_matrix: OnceLock<Option<[[f32; 3]; 3]>>,
}

/// pdfrust: print-accurate moxcms options — tetrahedral LUT interpolation
/// (matching LittleCMS2 / Adobe ACE) and high-precision barycentric weights
/// (avoiding crushed shadows and dark gradients).
#[inline]
fn high_quality_options(intent: RenderingIntent) -> TransformOptions {
    TransformOptions {
        rendering_intent: intent,
        interpolation_method: InterpolationMethod::Tetrahedral,
        barycentric_weight_scale: BarycentricWeightScale::High,
        ..TransformOptions::default()
    }
}

/// pdfrust: sRGB decoding / encoding tables for BPC and AbsoluteColorimetric.
static SRGB_TO_LIN: LazyLock<[f32; 256]> = LazyLock::new(|| {
    core::array::from_fn(|i| {
        let v = i as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    })
});

static LIN_TO_SRGB: LazyLock<Box<[u8; 4096]>> = LazyLock::new(|| {
    Box::new(core::array::from_fn(|i| {
        let v = i as f32 / 4095.0;
        let s = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    }))
});

/// pdfrust: CIE XYZ Y (luminance) of linear sRGB.
#[inline]
fn linear_xyz_y(r: f32, g: f32, b: f32) -> f32 {
    0.212_672_9 * r + 0.715_152_2 * g + 0.072_175_0 * b
}

type M3 = [[f32; 3]; 3];

fn mat_mul(a: &M3, b: &M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            o[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    o
}

/// pdfrust: D50 PCS white-point matrix in linear sRGB (for AbsoluteColorimetric).
fn media_white_matrix(profile: &ColorProfile) -> Option<M3> {
    const D50: [f32; 3] = [0.96422, 1.0, 0.82521];
    // sRGB -> XYZ(D65) -> Bradford D50
    const SRGB_TO_XYZ65: M3 = [
        [0.4124564, 0.3575761, 0.1804375],
        [0.2126729, 0.7151522, 0.0721750],
        [0.0193339, 0.1191920, 0.9503041],
    ];
    const XYZ65_TO_SRGB: M3 = [
        [3.2404542, -1.5371385, -0.4985314],
        [-0.9692660, 1.8760108, 0.0415560],
        [0.0556434, -0.2040259, 1.0572252],
    ];
    const D65_TO_D50: M3 = [
        [1.0478112, 0.0228866, -0.0501270],
        [0.0295424, 0.9904844, -0.0170491],
        [-0.0092345, 0.0150436, 0.7521316],
    ];
    const D50_TO_D65: M3 = [
        [0.9555766, -0.0230393, 0.0631636],
        [-0.0282895, 1.0099416, 0.0210077],
        [0.0122982, -0.0204830, 1.3299098],
    ];
    let w = profile.media_white_point?;
    if !(w.y > 0.0) {
        return None;
    }
    let f = [
        w.x as f32 / D50[0],
        w.y as f32 / D50[1],
        w.z as f32 / D50[2],
    ];
    if !f.iter().all(|v| v.is_finite() && *v > 0.2 && *v < 1.5) {
        return None;
    }
    if f.iter().all(|v| (*v - 1.0).abs() <= 0.002) {
        return None;
    }
    let diag = [[f[0], 0.0, 0.0], [0.0, f[1], 0.0], [0.0, 0.0, f[2]]];
    let to_pcs = mat_mul(&D65_TO_D50, &SRGB_TO_XYZ65);
    let from_pcs = mat_mul(&XYZ65_TO_SRGB, &D50_TO_D65);
    Some(mat_mul(&from_pcs, &mat_mul(&diag, &to_pcs)))
}

/// pdfrust: sRGB with Adobe black point compensation folded into its tone
/// curve: decoding a value gives `bp + (1 - bp) * srgb_eotf(v)`, so a
/// transform *to* this profile maps linear light `bp` (the source black
/// point, as neutral CIE Y) to code 0 and white to 255.
///
/// Black point compensation is `XYZ' = (XYZ - bp * W) / (1 - bp)` in the PCS;
/// for a matrix/TRC destination whose white is `W` that is the same affine
/// map on each linear channel, which is exactly what this curve inverts.
/// Folding it into the destination keeps the compensation in the transform's
/// own precision (before the 8-bit quantisation) at no per-pixel cost; a
/// lookup on the 8-bit result stretched the darkest codes 2..3x and gave
/// deep shadows a colour cast (red +2.6 of 255 against LittleCMS / Acrobat
/// on Coated FOGRA39).
fn srgb_with_black_point(bp: f32) -> ColorProfile {
    let mut dst = ColorProfile::new_srgb();
    // The curve below, not the CICP sRGB transfer function.
    dst.cicp = None;
    let k = (1.0 - bp).powf(1.0 / 2.4);
    let curve = ToneReprCurve::Parametric(vec![
        2.4,
        k / 1.055,
        0.055 * k / 1.055,
        (1.0 - bp) / 12.92,
        0.04045,
        bp,
        bp,
    ]);
    dst.red_trc = Some(curve.clone());
    dst.green_trc = Some(curve.clone());
    dst.blue_trc = Some(curve);
    dst
}

#[inline]
fn srgb_to_linear_f32(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn apply_abs_matrix(m: &M3, rgb: &mut [u8]) {
    let lin = &*SRGB_TO_LIN;
    let enc = &**LIN_TO_SRGB;
    for px in rgb.chunks_exact_mut(3) {
        let r = lin[px[0] as usize];
        let g = lin[px[1] as usize];
        let b = lin[px[2] as usize];
        let o0 = m[0][0] * r + m[0][1] * g + m[0][2] * b;
        let o1 = m[1][0] * r + m[1][1] * g + m[1][2] * b;
        let o2 = m[2][0] * r + m[2][1] * g + m[2][2] * b;
        px[0] = enc[((o0.clamp(0.0, 1.0) * 4095.0) + 0.5) as usize];
        px[1] = enc[((o1.clamp(0.0, 1.0) * 4095.0) + 0.5) as usize];
        px[2] = enc[((o2.clamp(0.0, 1.0) * 4095.0) + 0.5) as usize];
    }
}

#[derive(Clone)]
pub(crate) struct ICCProfile(Arc<ICCColorRepr>);

impl Debug for ICCProfile {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "ICCColor {{..}}")
    }
}

impl ICCProfile {
    pub(super) fn new(profile: &[u8], number_components: usize) -> Option<Self> {
        let src_profile = ColorProfile::new_from_slice(profile).ok()?;

        const SRGB_MARKER: &[u8] = b"sRGB";

        let is_srgb = profile
            .get(52..56)
            .map(|device_model| device_model == SRGB_MARKER)
            .unwrap_or(false);
        Self::new_from_src_profile(src_profile, is_srgb, number_components)
    }

    pub(super) fn new_from_src_profile(
        src_profile: ColorProfile,
        is_srgb: bool,
        number_components: usize,
    ) -> Option<Self> {
        let is_lab = src_profile.color_space == DataColorSpace::Lab;
        let src_layout = match number_components {
            1 => Layout::Gray,
            3 => Layout::Rgb,
            4 => Layout::Rgba,
            _ => {
                return None;
            }
        };

        let profile = Arc::new(src_profile.clone());
        let dest_profile = ColorProfile::new_srgb();
        // pdfrust: ISO 32000-1 §8.6.5.8 & Adobe Acrobat default to
        // RelativeColorimetric with Adobe Black Point Compensation; fall back
        // to Perceptual for profiles that only provide A2B0 (e.g. compact
        // input-only CMYK profiles).
        let rel_opts = high_quality_options(RenderingIntent::RelativeColorimetric);
        let perc_opts = high_quality_options(RenderingIntent::Perceptual);

        let transform_in_place_luma_u8 = if src_layout == Layout::Gray {
            let mut dest_luma_profile = ColorProfile::new_gray_with_gamma(1.0);
            dest_luma_profile.gray_trc = dest_profile.red_trc.clone();
            src_profile
                .create_in_place_transform_8bit(src_layout, &dest_luma_profile, rel_opts)
                .or_else(|_| {
                    src_profile.create_in_place_transform_8bit(
                        src_layout,
                        &dest_luma_profile,
                        perc_opts,
                    )
                })
                .ok()
        } else {
            None
        };
        let (transform_in_place_u8, in_place_rel) = if src_layout == Layout::Rgb {
            match src_profile.create_in_place_transform_8bit(src_layout, &dest_profile, rel_opts) {
                Ok(t) => (Some(t), true),
                Err(_) => (
                    src_profile
                        .create_in_place_transform_8bit(src_layout, &dest_profile, perc_opts)
                        .ok(),
                    false,
                ),
            }
        } else {
            (None, false)
        };
        let (transform_u8, plain_rel, default_uses_bpc) = if transform_in_place_u8.is_some() {
            (OnceLock::new(), OnceLock::new(), in_place_rel)
        } else {
            match src_profile.create_transform_8bit(
                src_layout,
                &dest_profile,
                Layout::Rgb,
                rel_opts,
            ) {
                // pdfrust: the default is this transform with black point
                // compensation, built on first use (`transform_u8`).
                Ok(t) => (OnceLock::new(), OnceLock::from(Some(t)), true),
                Err(_) => {
                    let t = src_profile
                        .create_transform_8bit(src_layout, &dest_profile, Layout::Rgb, perc_opts)
                        .ok()?;
                    (OnceLock::from(Some(t)), OnceLock::new(), false)
                }
            }
        };

        Some(Self(Arc::new(ICCColorRepr {
            number_components,
            is_srgb,
            is_lab,
            default_uses_bpc,
            src_layout,
            transform_u8,
            transform_in_place_u8,
            in_place_bpc: OnceLock::new(),
            transform_in_place_luma_u8,
            profile,
            by_intent: Default::default(),
            plain_rel,
            bp_y: OnceLock::new(),
            abs_matrix: OnceLock::new(),
        })))
    }

    /// pdfrust: RelativeColorimetric to plain sRGB, without black point
    /// compensation.
    fn plain_rel(&self) -> Option<&Arc<Transform8BitExecutor>> {
        self.0
            .plain_rel
            .get_or_init(|| {
                self.0
                    .profile
                    .create_transform_8bit(
                        self.0.src_layout,
                        &ColorProfile::new_srgb(),
                        Layout::Rgb,
                        high_quality_options(RenderingIntent::RelativeColorimetric),
                    )
                    .ok()
            })
            .as_ref()
    }

    /// pdfrust: RelativeColorimetric with Adobe black point compensation
    /// (cached in `by_intent[1]`): the transform goes to sRGB with the
    /// compensation folded into its tone curve (`srgb_with_black_point`),
    /// or to plain sRGB when the black point is already near zero.
    fn rel_bpc(&self) -> Option<&Arc<Transform8BitExecutor>> {
        self.0.by_intent[1]
            .get_or_init(|| {
                let compensated = self.black_point_y().and_then(|bp| {
                    self.0
                        .profile
                        .create_transform_8bit(
                            self.0.src_layout,
                            &srgb_with_black_point(bp),
                            Layout::Rgb,
                            high_quality_options(RenderingIntent::RelativeColorimetric),
                        )
                        .ok()
                });
                compensated.or_else(|| self.plain_rel().cloned())
            })
            .as_ref()
    }

    /// pdfrust: the source black point for Adobe black point compensation,
    /// as linear luminance (CIE Y, white = 1): what the profile's darkest
    /// black comes out as through RelativeColorimetric. `None` when it is
    /// already near zero (nothing to compensate) or implausibly light.
    ///
    /// For CMYK the black is the one the profile itself separates
    /// `Lab(0, 0, 0)` into with its perceptual table (Adobe's "Black Point
    /// Compensation" and LittleCMS `cmsDetectBlackPoint` do the same; the
    /// colorimetric table is the fallback). It is measured through a float
    /// transform: on Coated FOGRA39 that is Y = 0.0121 (L* 10.6), LittleCMS
    /// gets 0.0120, where the 8-bit transform's rounding gave 0.0117, which
    /// left the deep shadows about one code too light.
    fn black_point_y(&self) -> Option<f32> {
        *self.0.bp_y.get_or_init(|| {
            let y = self.probe_black_point()?;
            (y > 0.0005 && y < 0.5).then_some(y)
        })
    }

    fn probe_black_point(&self) -> Option<f32> {
        let lin = &*SRGB_TO_LIN;
        let srgb = ColorProfile::new_srgb();
        let rel = high_quality_options(RenderingIntent::RelativeColorimetric);
        // The plain 8-bit transform first: most RGB and gray profiles have a
        // black point of zero, and that needs no float transform.
        let coarse = |probe: &[u8]| -> Option<f32> {
            let mut rgb = [0u8; 3];
            self.plain_rel()?.transform(probe, &mut rgb).ok()?;
            Some(linear_xyz_y(
                lin[rgb[0] as usize],
                lin[rgb[1] as usize],
                lin[rgb[2] as usize],
            ))
        };
        let precise = |probe: &[u8]| -> Option<f32> {
            let t = self
                .0
                .profile
                .create_transform_f32(self.0.src_layout, &srgb, Layout::Rgb, rel)
                .ok()?;
            let input: Vec<f32> = probe.iter().map(|v| *v as f32 / 255.0).collect();
            let mut out = [0f32; 3];
            t.transform(&input, &mut out).ok()?;
            if !out.iter().all(|v| v.is_finite()) {
                return None;
            }
            Some(linear_xyz_y(
                srgb_to_linear_f32(out[0]),
                srgb_to_linear_f32(out[1]),
                srgb_to_linear_f32(out[2]),
            ))
        };
        let measure = |probe: &[u8]| -> Option<f32> {
            let y = coarse(probe)?;
            if y <= 0.0005 {
                return Some(y);
            }
            Some(precise(probe).unwrap_or(y))
        };
        match self.0.number_components {
            4 if self.0.profile.color_space == DataColorSpace::Cmyk => {
                let black = [
                    RenderingIntent::Perceptual,
                    RenderingIntent::RelativeColorimetric,
                ]
                .into_iter()
                .find_map(|intent| {
                    let fwd = srgb
                        .create_transform_8bit(
                            Layout::Rgb,
                            &self.0.profile,
                            Layout::Rgba,
                            high_quality_options(intent),
                        )
                        .ok()?;
                    let mut k = [0u8; 4];
                    fwd.transform(&[0, 0, 0], &mut k).ok()?;
                    Some(k)
                });
                match black {
                    Some(k) => measure(&k),
                    None => {
                        // Input-only CMYK profile (no B2A): probe dark ink combos.
                        let candidates: [[u8; 4]; 3] = [
                            [0, 0, 0, 255],
                            [180, 170, 170, 255],
                            [255, 255, 255, 255],
                        ];
                        candidates
                            .iter()
                            .filter_map(|c| measure(c))
                            .fold(None, |best: Option<f32>, y| {
                                Some(best.map_or(y, |b| b.min(y)))
                            })
                    }
                }
            }
            3 => measure(if self.0.is_lab { &[0u8, 128, 128] } else { &[0u8, 0, 0] }),
            1 => measure(&[0u8]),
            _ => None,
        }
    }

    /// pdfrust: media white-point scaling matrix for `AbsoluteColorimetric`.
    fn abs_matrix(&self) -> Option<&M3> {
        self.0
            .abs_matrix
            .get_or_init(|| media_white_matrix(&self.0.profile))
            .as_ref()
    }

    /// pdfrust: convert to sRGB with an explicit rendering intent.
    /// - `RelativeColorimetric` uses the profile's `A2B1` table with Adobe
    ///   Black Point Compensation (matching Adobe Acrobat / ACE).
    /// - `AbsoluteColorimetric` uses `A2B1` without BPC and scales by the
    ///   profile's media white point (`wtpt` relative to D50 PCS).
    /// - `Perceptual` and `Saturation` use `A2B0` and `A2B2` respectively.
    /// Returns `None` if the profile has no table for the requested intent.
    pub(super) fn convert_with_intent(
        &self,
        input: &[u8],
        output: &mut [u8],
        intent: crate::RenderingIntent,
    ) -> Option<()> {
        let (index, mox_intent) = match intent {
            crate::RenderingIntent::Perceptual => (0, RenderingIntent::Perceptual),
            crate::RenderingIntent::RelativeColorimetric => {
                (1, RenderingIntent::RelativeColorimetric)
            }
            crate::RenderingIntent::Saturation => (2, RenderingIntent::Saturation),
            // AbsoluteColorimetric reads A2B1 and applies wtpt media scaling below.
            crate::RenderingIntent::AbsoluteColorimetric => {
                (1, RenderingIntent::RelativeColorimetric)
            }
        };
        let transform = match intent {
            // With black point compensation, in the transform itself.
            crate::RenderingIntent::RelativeColorimetric => self.rel_bpc()?,
            // The colorimetric table as it is; the media white is applied below.
            crate::RenderingIntent::AbsoluteColorimetric => self.plain_rel()?,
            _ => self.0.by_intent[index]
                .get_or_init(|| {
                    self.0
                        .profile
                        .create_transform_8bit(
                            self.0.src_layout,
                            &ColorProfile::new_srgb(),
                            Layout::Rgb,
                            high_quality_options(mox_intent),
                        )
                        .ok()
                })
                .as_ref()?,
        };
        let abs = if intent == crate::RenderingIntent::AbsoluteColorimetric {
            self.abs_matrix()
        } else {
            None
        };

        let n = self.0.number_components;
        let pixels = input.len() / n;
        if pixels >= PARALLEL_MIN_PIXELS
            && input.len() == pixels * n
            && output.len() == pixels * 3
        {
            use rayon::prelude::*;

            let ok = input
                .par_chunks(PARALLEL_CHUNK_PIXELS * n)
                .zip(output.par_chunks_mut(PARALLEL_CHUNK_PIXELS * 3))
                .all(|(src, dst)| {
                    if transform.transform(src, dst).is_err() {
                        return false;
                    }
                    if let Some(m) = abs {
                        apply_abs_matrix(m, dst);
                    }
                    true
                });

            return ok.then_some(());
        }

        transform.transform(input, output).ok()?;
        if let Some(m) = abs {
            apply_abs_matrix(m, output);
        }
        Some(())
    }

    pub(super) fn number_components(&self) -> usize {
        self.0.number_components
    }

    pub(super) fn is_srgb(&self) -> bool {
        self.0.is_srgb
    }

    pub(super) fn is_lab(&self) -> bool {
        self.0.is_lab
    }

    /// The default transform: RelativeColorimetric with black point
    /// compensation, or perceptual for a profile without a colorimetric table.
    fn transform_u8(&self) -> Option<&Arc<Transform8BitExecutor>> {
        self.0
            .transform_u8
            .get_or_init(|| {
                if self.0.default_uses_bpc {
                    return self.rel_bpc().cloned();
                }
                self.0
                    .profile
                    .create_transform_8bit(
                        self.0.src_layout,
                        &ColorProfile::new_srgb(),
                        Layout::Rgb,
                        high_quality_options(RenderingIntent::Perceptual),
                    )
                    .ok()
            })
            .as_ref()
    }

    /// The default in-place RGB transform, with black point compensation
    /// where the default intent is RelativeColorimetric and the profile's
    /// black point is not already near zero.
    fn transform_in_place_u8(
        &self,
    ) -> Option<&Arc<dyn InPlaceTransformExecutor<u8> + Send + Sync>> {
        let plain = self.0.transform_in_place_u8.as_ref()?;
        if !self.0.default_uses_bpc {
            return Some(plain);
        }
        self.0
            .in_place_bpc
            .get_or_init(|| {
                let bp = self.black_point_y()?;
                self.0
                    .profile
                    .create_in_place_transform_8bit(
                        self.0.src_layout,
                        &srgb_with_black_point(bp),
                        high_quality_options(RenderingIntent::RelativeColorimetric),
                    )
                    .ok()
            })
            .as_ref()
            .or(Some(plain))
    }
}

/// pdfrust: buffers of at least this many pixels are converted in parallel
/// chunks (see README.pdfrust.md). A print image easily has hundreds of
/// megapixels, and the transform is a per-pixel LUT interpolation.
const PARALLEL_MIN_PIXELS: usize = 1 << 18;
const PARALLEL_CHUNK_PIXELS: usize = 1 << 16;

impl ToRgb for ICCProfile {
    fn convert(&self, input: &[u8], output: &mut [u8]) -> Option<()> {
        let transform = self.transform_u8()?;
        let n = self.0.number_components;
        let pixels = input.len() / n;

        if pixels >= PARALLEL_MIN_PIXELS && input.len() == pixels * n && output.len() == pixels * 3 {
            use rayon::prelude::*;

            let ok = input
                .par_chunks(PARALLEL_CHUNK_PIXELS * n)
                .zip(output.par_chunks_mut(PARALLEL_CHUNK_PIXELS * 3))
                .all(|(src, dst)| transform.transform(src, dst).is_ok());

            return ok.then_some(());
        }

        transform.transform(input, output).ok()?;

        Some(())
    }

    fn convert_in_place(&self, input: &mut [u8]) -> Option<()> {
        if !self.is_srgb() {
            let transform = self.transform_in_place_u8()?;

            if input.len() >= PARALLEL_MIN_PIXELS * 3 && input.len() % 3 == 0 {
                use rayon::prelude::*;

                let ok = input
                    .par_chunks_mut(PARALLEL_CHUNK_PIXELS * 3)
                    .all(|chunk| transform.transform(chunk).is_ok());

                return ok.then_some(());
            }

            transform.transform(input).ok()?;
        }

        Some(())
    }
}

impl ToLuma for ICCProfile {
    fn to_luma(&self, input: &mut [u8]) -> Option<()> {
        if self.number_components() != 1 {
            return None;
        }

        self.0
            .transform_in_place_luma_u8
            .as_ref()?
            .transform(input)
            .ok()?;

        Some(())
    }
}

#[cfg(test)]
mod pdfrust_tests {
    use super::*;

    fn noise(len: usize) -> Vec<u8> {
        (0..len as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect()
    }

    /// The parallel path must produce exactly what one serial transform does.
    #[test]
    fn parallel_cmyk_convert_matches_serial() {
        let profile =
            ICCProfile::new(include_bytes!("../../assets/CGATS001Compat-v2-micro.icc"), 4).unwrap();
        let pixels = PARALLEL_MIN_PIXELS + 12_345;
        let input = noise(pixels * 4);

        let mut parallel = vec![0_u8; pixels * 3];
        profile.convert(&input, &mut parallel).unwrap();

        let mut serial = vec![0_u8; pixels * 3];
        profile.transform_u8().unwrap().transform(&input, &mut serial).unwrap();

        assert!(parallel == serial);
    }

    #[test]
    fn parallel_rgb_in_place_matches_serial() {
        let profile =
            ICCProfile::new_from_src_profile(ColorProfile::new_adobe_rgb(), false, 3).unwrap();
        let pixels = PARALLEL_MIN_PIXELS + 777;

        let mut parallel = noise(pixels * 3);
        profile.convert_in_place(&mut parallel).unwrap();

        let mut serial = noise(pixels * 3);
        profile.transform_in_place_u8().unwrap().transform(&mut serial).unwrap();

        assert!(parallel == serial);
        assert!(serial != noise(pixels * 3));
    }

    /// The rendering intent selects the profile's A2B table: a profile with
    /// only a perceptual table converts perceptually and cannot do
    /// colorimetric (callers fall back), and the other way round.
    #[test]
    fn rendering_intent_selects_the_lut() {
        let data = include_bytes!("../../assets/CGATS001Compat-v2-micro.icc");
        let full = ColorProfile::new_from_slice(data).unwrap();
        let table = full.lut_a_to_b_perceptual.clone().or(full.lut_a_to_b_colorimetric.clone()).unwrap();
        let only = |perceptual: bool| {
            let mut p = full.clone();
            p.lut_a_to_b_perceptual = perceptual.then(|| table.clone());
            p.lut_a_to_b_colorimetric = (!perceptual).then(|| table.clone());
            p.lut_a_to_b_saturation = None;
            ICCProfile::new_from_src_profile(p, false, 4)
        };
        let input = [10_u8, 120, 30, 5];
        let mut out = [0_u8; 3];
        let perceptual = only(true).unwrap();
        assert!(perceptual.convert_with_intent(&input, &mut out, crate::RenderingIntent::Perceptual).is_some());
        let mut default = [0_u8; 3];
        perceptual.convert(&input, &mut default).unwrap();
        assert_eq!(out, default);
        assert!(perceptual.convert_with_intent(&input, &mut out, crate::RenderingIntent::RelativeColorimetric).is_none());
        assert!(perceptual.convert_with_intent(&input, &mut out, crate::RenderingIntent::Saturation).is_none());
        if let Some(colorimetric) = only(false) {
            assert!(colorimetric.convert_with_intent(&input, &mut out, crate::RenderingIntent::RelativeColorimetric).is_some());
            assert_eq!(out, default, "same table, same result");
            assert!(colorimetric.convert_with_intent(&input, &mut out, crate::RenderingIntent::Perceptual).is_none());
        }
    }

    /// Black point compensation is part of the default transform. The source
    /// here is sRGB with a lifted black (its darkest value is 2 % luminance,
    /// like a print profile's black): compensated, its black is sRGB black
    /// and the whole ramp comes out as it went in (source and destination
    /// curves cancel); the colorimetric table alone gives a dark grey, which
    /// is what AbsoluteColorimetric still shows.
    #[test]
    fn black_point_compensation_is_in_the_transform() {
        let profile = ICCProfile::new_from_src_profile(srgb_with_black_point(0.02), false, 3).unwrap();
        assert!(profile.0.default_uses_bpc);
        let bp = profile.black_point_y().expect("the lifted black is measured");
        assert!((bp - 0.02).abs() < 0.001, "black point Y {bp}");

        let mut plain = [0_u8; 3];
        profile.plain_rel().unwrap().transform(&[0, 0, 0], &mut plain).unwrap();
        assert!(plain.iter().all(|v| (38..=40).contains(v)), "uncompensated black {plain:?}");

        let ramp: Vec<u8> = (0..=255_u8).flat_map(|v| [v, v, v]).collect();
        let mut out = vec![0_u8; ramp.len()];
        profile.convert(&ramp, &mut out).unwrap();
        assert_eq!(&out[..3], &[0, 0, 0], "compensated black");
        assert_eq!(&out[out.len() - 3..], &[255, 255, 255], "white");
        for (i, o) in ramp.iter().zip(&out) {
            assert!(i.abs_diff(*o) <= 1, "ramp {i} came out as {o}");
        }

        // The in-place path and RelativeColorimetric named explicitly agree.
        let mut in_place = ramp.clone();
        profile.convert_in_place(&mut in_place).unwrap();
        for (a, b) in in_place.iter().zip(&out) {
            assert!(a.abs_diff(*b) <= 1, "in place {a} vs {b}");
        }
        let mut named = vec![0_u8; ramp.len()];
        profile.convert_with_intent(&ramp, &mut named, crate::RenderingIntent::RelativeColorimetric).unwrap();
        assert_eq!(named, out);

        // AbsoluteColorimetric is not compensated.
        let mut absolute = [0_u8; 3];
        profile.convert_with_intent(&[0, 0, 0], &mut absolute, crate::RenderingIntent::AbsoluteColorimetric).unwrap();
        assert!(absolute.iter().all(|v| *v >= 30), "absolute colorimetric black {absolute:?}");

        // A profile whose black is already black is left alone.
        let srgb = ICCProfile::new_from_src_profile(ColorProfile::new_adobe_rgb(), false, 3).unwrap();
        assert_eq!(srgb.black_point_y(), None);
    }

    /// Mismatched lengths still fail like the serial transform does.
    #[test]
    fn convert_rejects_bad_lengths() {
        let profile =
            ICCProfile::new(include_bytes!("../../assets/CGATS001Compat-v2-micro.icc"), 4).unwrap();
        let pixels = PARALLEL_MIN_PIXELS;
        let input = noise(pixels * 4);
        let mut short = vec![0_u8; pixels * 3 - 3];

        assert!(profile.convert(&input, &mut short).is_none());
    }
}
