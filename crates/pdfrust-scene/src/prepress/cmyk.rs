//! RGB to CMYK for the output preview: through the document's output intent
//! profile (moxcms, sRGB to the profile's CMYK, perceptual intent) when it
//! has one that can be used that way, otherwise a generic conversion with
//! moderate black generation (not the naive `K = 1 - max(R, G, B)`, which
//! puts every neutral on the black plate alone and every dark colour at
//! 100 % K).

use std::sync::Arc;

use moxcms::{
    BarycentricWeightScale, ColorProfile, DataColorSpace, InterpolationMethod, Layout,
    RenderingIntent, Transform8BitExecutor, TransformOptions,
};

use super::color::{self, M3};

/// The rendering intent of a conversion to the output profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ProofIntent {
    #[default]
    Perceptual,
    RelativeColorimetric,
    Saturation,
    /// Relative colorimetric with the source white kept as it is (not
    /// mapped to the paper white).
    AbsoluteColorimetric,
}

impl ProofIntent {
    pub const ALL: [ProofIntent; 4] =
        [ProofIntent::Perceptual, ProofIntent::RelativeColorimetric, ProofIntent::Saturation, ProofIntent::AbsoluteColorimetric];

    /// The PDF name (`/RI`).
    pub fn name(self) -> &'static str {
        match self {
            ProofIntent::Perceptual => "Perceptual",
            ProofIntent::RelativeColorimetric => "RelativeColorimetric",
            ProofIntent::Saturation => "Saturation",
            ProofIntent::AbsoluteColorimetric => "AbsoluteColorimetric",
        }
    }

    /// The profile tables moxcms reads (absolute colorimetric uses the
    /// colorimetric tables; the white point scaling is done here).
    fn tables(self) -> RenderingIntent {
        match self {
            ProofIntent::Perceptual => RenderingIntent::Perceptual,
            ProofIntent::Saturation => RenderingIntent::Saturation,
            ProofIntent::RelativeColorimetric | ProofIntent::AbsoluteColorimetric => RenderingIntent::RelativeColorimetric,
        }
    }
}

/// An affine map in linear sRGB applied before the profile:
/// `lin' = m * lin + offset`.
#[derive(Clone, Copy)]
struct Pre {
    m: M3,
    offset: [f32; 3],
}

impl Pre {
    fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let l = color::mul(&self.m, rgb.map(color::srgb_to_linear));
        [l[0] + self.offset[0], l[1] + self.offset[1], l[2] + self.offset[2]].map(color::linear_to_srgb)
    }
}

pub(crate) struct RgbToCmyk {
    icc: Option<Arc<Transform8BitExecutor>>,
    pre: Option<Pre>,
    /// Relative colorimetric sRGB to CMYK and back, for gamut checks.
    gamut: Option<(Arc<Transform8BitExecutor>, Arc<Transform8BitExecutor>)>,
}

/// High-accuracy ICC options matching Adobe ACE / LittleCMS2 tetrahedral
/// interpolation without dark-zone quantization.
fn high_quality_options(intent: RenderingIntent) -> TransformOptions {
    TransformOptions {
        rendering_intent: intent,
        barycentric_weight_scale: BarycentricWeightScale::High,
        interpolation_method: InterpolationMethod::Tetrahedral,
        ..Default::default()
    }
}

/// CMYK (8-bit, `Layout::Rgba`) to sRGB (8-bit RGB) through profile `dst`.
pub(crate) fn cmyk_to_srgb(dst: &ColorProfile, intent: RenderingIntent) -> Option<Arc<Transform8BitExecutor>> {
    dst.create_transform_8bit(Layout::Rgba, &ColorProfile::new_srgb(), Layout::Rgb, high_quality_options(intent)).ok()
}

/// sRGB to CMYK through profile `dst`.
pub(crate) fn srgb_to_cmyk(dst: &ColorProfile, intent: RenderingIntent) -> Option<Arc<Transform8BitExecutor>> {
    ColorProfile::new_srgb().create_transform_8bit(Layout::Rgb, dst, Layout::Rgba, high_quality_options(intent)).ok()
}

/// A parsed CMYK output profile, `None` for anything else.
pub(crate) fn cmyk_profile(data: &[u8]) -> Option<ColorProfile> {
    let p = ColorProfile::new_from_slice(data).ok()?;
    (p.color_space == DataColorSpace::Cmyk).then_some(p)
}

/// The paper white of a profile relative to the PCS white, per XYZ
/// component (the media white point over D50; 1, 1, 1 without one).
pub(crate) fn paper_factors(p: &ColorProfile) -> [f32; 3] {
    match p.media_white_point {
        Some(w) if w.y > 0.0 => {
            // Normalized to Y = 1 relative to D50, so only the tint counts in
            // the adaptation, and Y the paper's lightness.
            let f = [w.x as f32 / color::D50[0], w.y as f32 / color::D50[1], w.z as f32 / color::D50[2]];
            if f.iter().all(|v| v.is_finite() && *v > 0.2 && *v < 1.5) { f } else { [1.0; 3] }
        }
        _ => [1.0; 3],
    }
}

impl RgbToCmyk {
    pub fn generic() -> Self {
        Self { icc: None, pre: None, gamut: None }
    }

    /// A conversion to the CMYK of ICC profile `data`; `None` when it is not
    /// a CMYK output profile moxcms can convert to (no `B2A` tables, ...).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_profile(data: &[u8]) -> Option<Self> {
        Self::from_profile_with(data, ProofIntent::Perceptual, false, false)
    }

    /// [`from_profile`](Self::from_profile) with a rendering intent, black
    /// point compensation (relative colorimetric only: the source black is
    /// mapped to the profile's black, not clipped to it) and gamut checks.
    pub fn from_profile_with(data: &[u8], intent: ProofIntent, bpc: bool, gamut: bool) -> Option<Self> {
        let dst = cmyk_profile(data)?;
        let t = srgb_to_cmyk(&dst, intent.tables())?;
        // Sanity check: white is (almost) no ink, black a lot of it.
        let mut out = [0u8; 8];
        t.transform(&[255, 255, 255, 0, 0, 0], &mut out).ok()?;
        let white: u32 = out[..4].iter().map(|v| *v as u32).sum();
        let black: u32 = out[4..].iter().map(|v| *v as u32).sum();
        if !(white < 40 && black >= 200) {
            return None;
        }
        let need_rel = bpc || gamut || intent == ProofIntent::AbsoluteColorimetric;
        let rel = if need_rel {
            let fwd = srgb_to_cmyk(&dst, RenderingIntent::RelativeColorimetric)?;
            let back = cmyk_to_srgb(&dst, RenderingIntent::RelativeColorimetric)?;
            Some((fwd, back))
        } else {
            None
        };
        let pre = match intent {
            ProofIntent::AbsoluteColorimetric => {
                // Source XYZ kept: relative destination XYZ = XYZ * D50 / paper.
                let f = paper_factors(&dst);
                let s = color::diag([1.0 / f[0], 1.0 / f[1], 1.0 / f[2]]);
                let to_pcs = color::mat_mul(&color::D65_TO_D50, &color::SRGB_TO_XYZ65);
                let from_pcs = color::mat_mul(&color::XYZ65_TO_SRGB, &color::D50_TO_D65);
                Some(Pre { m: color::mat_mul(&from_pcs, &color::mat_mul(&s, &to_pcs)), offset: [0.0; 3] })
            }
            ProofIntent::RelativeColorimetric if bpc => {
                // The darkest colour the profile reproduces.
                let (fwd, back) = rel.as_ref()?;
                let mut k = [0u8; 4];
                let mut rgb = [0u8; 3];
                fwd.transform(&[0, 0, 0], &mut k).ok()?;
                back.transform(&k, &mut rgb).ok()?;
                let lin = rgb.map(|v| color::srgb_to_linear(v as f32 / 255.0));
                let bp = color::linear_y(lin).clamp(0.0, 0.5);
                Some(Pre { m: color::diag([1.0 - bp; 3]), offset: [bp; 3] })
            }
            _ => None,
        };
        Some(Self { icc: Some(t), pre, gamut: if gamut { rel } else { None } })
    }

    /// Through an ICC profile (not the generic formula).
    pub fn is_icc(&self) -> bool {
        self.icc.is_some()
    }

    /// Gamut checks are made (see [`out_of_gamut`](Self::out_of_gamut)).
    pub fn checks_gamut(&self) -> bool {
        self.gamut.is_some()
    }

    fn pre(&self, rgb: [f32; 3]) -> [f32; 3] {
        match &self.pre {
            Some(p) => p.apply(rgb),
            None => rgb,
        }
    }

    /// Whether the output profile cannot reproduce sRGB colour `rgb` (the
    /// relative colorimetric round trip differs by more than
    /// [`color::GAMUT_DELTA_E`]); `false` without gamut checks.
    pub fn out_of_gamut(&self, rgb: [f32; 3]) -> bool {
        let Some((fwd, back)) = &self.gamut else { return false };
        let src = self.pre(rgb);
        let px = src.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
        let (mut k, mut o) = ([0u8; 4], [0u8; 3]);
        if fwd.transform(&px, &mut k).is_err() || back.transform(&k, &mut o).is_err() {
            return false;
        }
        let a = color::srgb_to_lab(px.map(|v| v as f32 / 255.0));
        let b = color::srgb_to_lab(o.map(|v| v as f32 / 255.0));
        color::delta_e(a, b) > color::GAMUT_DELTA_E
    }

    /// [`out_of_gamut`](Self::out_of_gamut) for RGB8 pixels: 255 where out
    /// of gamut, 0 elsewhere; `None` without gamut checks.
    pub fn out_of_gamut_many(&self, rgb: &[u8]) -> Option<Vec<u8>> {
        let (fwd, back) = self.gamut.as_ref()?;
        let n = rgb.len() / 3;
        let src = self.pre_bytes(&rgb[..n * 3]);
        let src = src.as_deref().unwrap_or(&rgb[..n * 3]);
        let mut k = vec![0u8; n * 4];
        let mut o = vec![0u8; n * 3];
        fwd.transform(src, &mut k).ok()?;
        back.transform(&k, &mut o).ok()?;
        let lut = color::linear_lut();
        let lab = |p: &[u8]| {
            let l = [lut[p[0] as usize], lut[p[1] as usize], lut[p[2] as usize]];
            color::xyz50_to_lab(color::mul(&color::D65_TO_D50, color::mul(&color::SRGB_TO_XYZ65, l)))
        };
        let mut out = vec![0u8; n];
        let mut last: Option<([u8; 6], u8)> = None;
        for i in 0..n {
            let (a, b) = (&src[i * 3..i * 3 + 3], &o[i * 3..i * 3 + 3]);
            let key = [a[0], a[1], a[2], b[0], b[1], b[2]];
            out[i] = match last {
                Some((k, v)) if k == key => v,
                _ => {
                    let v = if color::delta_e(lab(a), lab(b)) > color::GAMUT_DELTA_E { 255 } else { 0 };
                    last = Some((key, v));
                    v
                }
            };
        }
        Some(out)
    }

    /// RGB8 pixels through the pre-map, `None` without one.
    fn pre_bytes(&self, rgb: &[u8]) -> Option<Vec<u8>> {
        let p = self.pre.as_ref()?;
        let lut = color::linear_lut();
        let enc = color::encode_lut();
        let mut out = Vec::with_capacity(rgb.len());
        for px in rgb.as_chunks::<3>().0 {
            let l = color::mul(&p.m, [lut[px[0] as usize], lut[px[1] as usize], lut[px[2] as usize]]);
            for k in 0..3 {
                out.push(color::encode(&enc, l[k] + p.offset[k]));
            }
        }
        Some(out)
    }

    /// One colour, components 0..1.
    pub fn one(&self, rgb: [f32; 3]) -> [f32; 4] {
        match &self.icc {
            Some(t) => {
                let px = self.pre(rgb).map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                let mut out = [0u8; 4];
                if t.transform(&px, &mut out).is_ok() {
                    return out.map(|v| v as f32 / 255.0);
                }
                generic(rgb)
            }
            None => generic(rgb),
        }
    }

    /// RGB8 pixels to four planes (C, M, Y, K), 0..255 ink.
    pub fn planes(&self, rgb: &[u8]) -> [Vec<u8>; 4] {
        let n = rgb.len() / 3;
        let mut planes: [Vec<u8>; 4] = std::array::from_fn(|_| vec![0u8; n]);
        if let Some(t) = &self.icc {
            let mut cmyk = vec![0u8; n * 4];
            let pre = self.pre_bytes(&rgb[..n * 3]);
            if t.transform(pre.as_deref().unwrap_or(&rgb[..n * 3]), &mut cmyk).is_ok() {
                for (i, px) in cmyk.as_chunks::<4>().0.iter().enumerate() {
                    for p in 0..4 {
                        planes[p][i] = px[p];
                    }
                }
                return planes;
            }
        }
        for (i, px) in rgb.as_chunks::<3>().0.iter().enumerate() {
            let v = generic([px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0]);
            for p in 0..4 {
                planes[p][i] = (v[p] * 255.0 + 0.5) as u8;
            }
        }
        planes
    }
}

/// Generic RGB to CMYK: black generation starts in the darker third of the
/// gray component and reaches 90 % K for black, with 30 % under colour
/// removal there (black is C70 M70 Y70 K90, 300 % total, like a
/// typical coated profile); saturated colours keep K = 0, neutrals are
/// carried by C, M and Y with some K, not by K alone.
pub(crate) fn generic(rgb: [f32; 3]) -> [f32; 4] {
    let [c, m, y] = rgb.map(|v| 1.0 - v.clamp(0.0, 1.0));
    let gray = c.min(m).min(y);
    let f = ((gray - 0.35) / 0.65).clamp(0.0, 1.0).powf(1.6);
    let k = 0.9 * f;
    let ucr = 0.3 * f;
    [(c - ucr).clamp(0.0, 1.0), (m - ucr).clamp(0.0, 1.0), (y - ucr).clamp(0.0, 1.0), k]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_conversion_is_sane() {
        // Saturated colours: no black.
        assert_eq!(generic([1.0, 0.0, 0.0]), [0.0, 1.0, 1.0, 0.0]);
        assert_eq!(generic([1.0, 1.0, 1.0]), [0.0, 0.0, 0.0, 0.0]);
        // Black: rich, 300 %, not K alone.
        let b = generic([0.0, 0.0, 0.0]);
        let tac: f32 = b.iter().sum();
        assert!((tac - 3.0).abs() < 0.01 && b[3] > 0.85 && b[0] > 0.65, "{b:?}");
        // Mid gray: mostly C, M, Y with a little K.
        let g = generic([0.5, 0.5, 0.5]);
        assert!(g[3] > 0.0 && g[3] < 0.2 && g[0] > 0.4, "{g:?}");
        // Monotonic in darkness.
        let mut last = -1.0;
        for i in 0..=20 {
            let v = 1.0 - i as f32 / 20.0;
            let t: f32 = generic([v, v, v]).iter().sum();
            assert!(t >= last, "{i}: {t} < {last}");
            last = t;
        }
    }

    #[test]
    fn profiles_without_b2a_fall_back() {
        // An input-only CMYK profile (A2B0 only) cannot be converted to.
        let p = include_bytes!("../../../../vendor/hayro-interpret/assets/CGATS001Compat-v2-micro.icc");
        assert!(RgbToCmyk::from_profile(p).is_none());
        assert!(RgbToCmyk::from_profile(b"not a profile").is_none());
        let c = RgbToCmyk::generic();
        assert!(!c.is_icc());
        let planes = c.planes(&[255, 0, 0, 0, 0, 0]);
        assert_eq!((planes[1][0], planes[2][0], planes[3][0]), (255, 255, 0));
        assert!(planes[3][1] > 200);
    }

    /// With a real CMYK output profile (Windows ships `RSWOP.icm`; skipped
    /// where it is missing): white is no ink, red is mostly M + Y, black is a
    /// rich black under 400 %.
    #[test]
    fn output_profile_conversion() {
        let path = std::path::Path::new(r"C:\Windows\System32\spool\drivers\color\RSWOP.icm");
        let Ok(data) = std::fs::read(path) else { return };
        let c = RgbToCmyk::from_profile(&data).expect("RSWOP converts");
        assert!(c.is_icc());
        let w = c.one([1.0, 1.0, 1.0]);
        assert!(w.iter().sum::<f32>() < 0.1, "{w:?}");
        let r = c.one([1.0, 0.0, 0.0]);
        assert!(r[1] > 0.6 && r[2] > 0.6 && r[0] < 0.3, "{r:?}");
        let b = c.one([0.0, 0.0, 0.0]);
        let tac: f32 = b.iter().sum();
        assert!(tac > 0.9 && tac <= 4.0 && b[3] > 0.5, "{b:?}");
        let planes = c.planes(&[255, 0, 0]);
        assert!(planes[1][0] > 200);
    }
}
