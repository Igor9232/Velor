//! Small colour math for the print tools: sRGB encoding, linear sRGB, CIE
//! XYZ (D65 and D50, Bradford adaptation), CIE Lab (D50, the ICC PCS
//! white) and colour differences. Everything is `f32`, components 0..1
//! except Lab (L 0..100, a and b about -128..127).

/// D50 white (the ICC profile connection space), Y = 1.
pub(crate) const D50: [f32; 3] = [0.9642, 1.0, 0.8249];

/// Colour difference (CIE76 ΔE*ab) above which a colour counts as not
/// reproduced by an output profile. Round trips through 8-bit profile
/// tables differ by 1..3 for colours well inside the gamut.
pub const GAMUT_DELTA_E: f32 = 6.0;

pub(crate) type M3 = [[f32; 3]; 3];

pub(crate) fn mul(m: &M3, v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

pub(crate) fn mat_mul(a: &M3, b: &M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for (i, row) in o.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    o
}

pub(crate) fn diag(d: [f32; 3]) -> M3 {
    [[d[0], 0.0, 0.0], [0.0, d[1], 0.0], [0.0, 0.0, d[2]]]
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn invert(m: &M3) -> Option<M3> {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if det.abs() < 1e-12 || !det.is_finite() {
        return None;
    }
    let d = 1.0 / det;
    Some([
        [
            (m[1][1] * m[2][2] - m[1][2] * m[2][1]) * d,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * d,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * d,
        ],
        [
            (m[1][2] * m[2][0] - m[1][0] * m[2][2]) * d,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * d,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * d,
        ],
        [
            (m[1][0] * m[2][1] - m[1][1] * m[2][0]) * d,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * d,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * d,
        ],
    ])
}

/// Linear sRGB to XYZ (D65).
pub(crate) const SRGB_TO_XYZ65: M3 = [[0.4124, 0.3576, 0.1805], [0.2126, 0.7152, 0.0722], [0.0193, 0.1192, 0.9505]];
/// XYZ (D65) to linear sRGB.
pub(crate) const XYZ65_TO_SRGB: M3 = [[3.2406, -1.5372, -0.4986], [-0.9689, 1.8758, 0.0415], [0.0557, -0.2040, 1.0570]];
/// Bradford adaptation D65 to D50.
pub(crate) const D65_TO_D50: M3 = [[1.0479, 0.0229, -0.0502], [0.0296, 0.9904, -0.0171], [-0.0092, 0.0151, 0.7519]];
/// Bradford adaptation D50 to D65.
pub(crate) const D50_TO_D65: M3 = [[0.9555, -0.0231, 0.0633], [-0.0284, 1.0100, 0.0210], [0.0123, -0.0205, 1.3304]];

pub(crate) fn srgb_to_linear(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

pub(crate) fn linear_to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// sRGB (encoded, 0..1) to XYZ relative to D50 (the PCS).
pub(crate) fn srgb_to_xyz50(rgb: [f32; 3]) -> [f32; 3] {
    mul(&D65_TO_D50, mul(&SRGB_TO_XYZ65, rgb.map(srgb_to_linear)))
}

/// XYZ (D50) to linear sRGB (unclamped).
pub(crate) fn xyz50_to_linear(xyz: [f32; 3]) -> [f32; 3] {
    mul(&XYZ65_TO_SRGB, mul(&D50_TO_D65, xyz))
}

pub(crate) fn xyz50_to_lab(xyz: [f32; 3]) -> [f32; 3] {
    let f = |t: f32| if t > 216.0 / 24389.0 { t.cbrt() } else { (24389.0 / 27.0 * t + 16.0) / 116.0 };
    let (fx, fy, fz) = (f(xyz[0] / D50[0]), f(xyz[1] / D50[1]), f(xyz[2] / D50[2]));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

pub(crate) fn lab_to_xyz50(lab: [f32; 3]) -> [f32; 3] {
    let fy = (lab[0] + 16.0) / 116.0;
    let fx = fy + lab[1] / 500.0;
    let fz = fy - lab[2] / 200.0;
    let inv = |f: f32| if f * f * f > 216.0 / 24389.0 { f * f * f } else { (116.0 * f - 16.0) / (24389.0 / 27.0) };
    [inv(fx) * D50[0], inv(fy) * D50[1], inv(fz) * D50[2]]
}

pub(crate) fn srgb_to_lab(rgb: [f32; 3]) -> [f32; 3] {
    xyz50_to_lab(srgb_to_xyz50(rgb))
}

/// Lab (D50) to encoded sRGB, clipped to 0..1.
pub(crate) fn lab_to_srgb(lab: [f32; 3]) -> [f32; 3] {
    xyz50_to_linear(lab_to_xyz50(lab)).map(linear_to_srgb)
}

/// CIE76 colour difference.
pub fn delta_e(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// sRGB decoding table for 8-bit values.
pub(crate) fn linear_lut() -> [f32; 256] {
    std::array::from_fn(|i| srgb_to_linear(i as f32 / 255.0))
}

/// Encoding table: linear 0..1 in 4096 steps to sRGB bytes.
pub(crate) fn encode_lut() -> Vec<u8> {
    (0..4096).map(|i| (linear_to_srgb(i as f32 / 4095.0) * 255.0 + 0.5) as u8).collect()
}

pub(crate) fn encode(lut: &[u8], v: f32) -> u8 {
    lut[((v.clamp(0.0, 1.0) * 4095.0) + 0.5) as usize]
}

/// Luminosity (`Lum`) of an additive colour, ISO 32000 11.3.5.3.
pub(crate) fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

/// CIE XYZ Y luminance of linear sRGB (`SRGB_TO_XYZ65` middle row), used for
/// black-point calculations in linear light.
pub(crate) fn linear_y(lin: [f32; 3]) -> f32 {
    0.2126729 * lin[0] + 0.7151522 * lin[1] + 0.0721750 * lin[2]
}

/// Edge length of the 3D display colour-management LUT (`33 × 33 × 33`).
pub const DISPLAY_LUT_SIZE: u32 = 33;

/// A 3D sRGB-to-monitor colour lookup table ready for upload as an
/// `Rgba8Unorm` 3D texture (`x` = R fastest, `y` = G, `z` = B).
#[derive(Debug, Clone)]
pub struct DisplayLut {
    pub size: u32,
    pub rgba: Vec<u8>,
    pub description: Option<String>,
    /// True when the monitor profile matches sRGB closely enough that a GPU
    /// lookup is unnecessary.
    pub is_identity: bool,
}

/// Build an sRGB-to-display 3D LUT from a monitor ICC/ICM profile.
///
/// Rejects non-RGB profiles, HDR/PQ/HLG/linear transfer profiles (which must
/// not be applied to SDR 8-bit sRGB content), and profiles that fail endpoint
/// sanity checks.
pub fn build_display_lut(icc: &[u8], size: u32) -> Option<DisplayLut> {
    use moxcms::{
        BarycentricWeightScale, ColorProfile, DataColorSpace, InterpolationMethod, Layout,
        RenderingIntent, TransferCharacteristics, TransformOptions,
    };

    if !(2..=65).contains(&size) {
        return None;
    }
    let dst = ColorProfile::new_from_slice(icc).ok()?;
    if dst.color_space != DataColorSpace::Rgb {
        return None;
    }
    if let Some(cicp) = &dst.cicp {
        if matches!(
            cicp.transfer_characteristics,
            TransferCharacteristics::Smpte2084
                | TransferCharacteristics::Hlg
                | TransferCharacteristics::Linear
        ) {
            return None;
        }
    }
    let opts = TransformOptions {
        rendering_intent: RenderingIntent::RelativeColorimetric,
        barycentric_weight_scale: BarycentricWeightScale::High,
        interpolation_method: InterpolationMethod::Tetrahedral,
        ..Default::default()
    };
    let srgb = ColorProfile::new_srgb();
    let xform = srgb.create_transform_8bit(Layout::Rgb, &dst, Layout::Rgb, opts).ok()?;

    // Endpoint and mid-gray sanity check: guards against HDR, broken, or
    // inverted profiles.
    let probe_in = [0u8, 0, 0, 128, 128, 128, 255, 255, 255];
    let mut probe_out = [0u8; 9];
    xform.transform(&probe_in, &mut probe_out).ok()?;
    if probe_out[0..3].iter().any(|&v| v > 16)
        || probe_out[6..9].iter().any(|&v| v < 240)
        || probe_out[3..6].iter().any(|&v| !(40..=220).contains(&v))
    {
        return None;
    }

    let n = size as usize;
    let total = n * n * n;
    let mut src = Vec::with_capacity(total * 3);
    let step = |i: usize| -> u8 { ((i * 255 + (n - 1) / 2) / (n - 1)) as u8 };
    for b in 0..n {
        let bv = step(b);
        for g in 0..n {
            let gv = step(g);
            for r in 0..n {
                src.push(step(r));
                src.push(gv);
                src.push(bv);
            }
        }
    }
    let mut mapped = vec![0u8; total * 3];
    xform.transform(&src, &mut mapped).ok()?;

    let mut max_diff = 0u8;
    let mut rgba = Vec::with_capacity(total * 4);
    for (s, d) in src.as_chunks::<3>().0.iter().zip(mapped.as_chunks::<3>().0.iter()) {
        for c in 0..3 {
            max_diff = max_diff.max(s[c].abs_diff(d[c]));
        }
        rgba.extend_from_slice(&[d[0], d[1], d[2], 255]);
    }
    let description = super::info::icc_info(icc).and_then(|i| i.description);
    Some(DisplayLut { size, rgba, description, is_identity: max_diff <= 1 })
}

fn clip_color(c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut c = c;
    if n < 0.0 && l - n > 1e-9 {
        c = c.map(|v| l + (v - l) * l / (l - n));
    }
    if x > 1.0 && x - l > 1e-9 {
        c = c.map(|v| l + (v - l) * (1.0 - l) / (x - l));
    }
    c
}

pub(crate) fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    clip_color(c.map(|v| v + d))
}

pub(crate) fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

pub(crate) fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    // Indices of the max, mid and min components.
    let mut idx = [0usize, 1, 2];
    idx.sort_by(|a, b| c[*a].partial_cmp(&c[*b]).unwrap_or(std::cmp::Ordering::Equal));
    let (min, mid, max) = (idx[0], idx[1], idx[2]);
    let mut o = [0.0f32; 3];
    if c[max] > c[min] {
        o[mid] = (c[mid] - c[min]) * s / (c[max] - c[min]);
        o[max] = s;
    }
    o[min] = 0.0;
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for rgb in [[1.0, 1.0, 1.0], [0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.2, 0.5, 0.8]] {
            let lab = srgb_to_lab(rgb);
            let back = lab_to_srgb(lab);
            for k in 0..3 {
                assert!((back[k] - rgb[k]).abs() < 0.01, "{rgb:?} -> {lab:?} -> {back:?}");
            }
        }
        let w = srgb_to_lab([1.0, 1.0, 1.0]);
        assert!((w[0] - 100.0).abs() < 0.5 && w[1].abs() < 1.0 && w[2].abs() < 1.0, "{w:?}");
        let m = [[2.0, 1.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 3.0]];
        let i = invert(&m).unwrap();
        let p = mat_mul(&m, &i);
        for (r, row) in p.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                assert!((v - if r == c { 1.0 } else { 0.0 }).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn non_separable_helpers() {
        let c = set_lum([1.0, 0.0, 0.0], 0.5);
        assert!((lum(c) - 0.5).abs() < 1e-4 && c.iter().all(|v| (0.0..=1.0).contains(v)), "{c:?}");
        let s = set_sat([0.2, 0.6, 0.4], 0.8);
        assert!((sat(s) - 0.8).abs() < 1e-5 && s[0] == 0.0, "{s:?}");
    }

    #[test]
    fn display_lut_handles_srgb_wide_gamut_and_rejects_cmyk() {
        use moxcms::ColorProfile;
        // sRGB monitor profile -> identity LUT (bypassed on GPU).
        let srgb_bytes = ColorProfile::new_srgb().encode().expect("encode srgb");
        let lut = build_display_lut(&srgb_bytes, 17).expect("srgb display lut");
        assert!(lut.is_identity, "sRGB monitor should be detected as identity");
        assert_eq!(lut.rgba.len(), 17 * 17 * 17 * 4);

        // Wide-gamut Display P3 monitor -> valid non-identity LUT that pulls
        // saturated sRGB red/green inward (prevents oversaturation on P3 screens).
        let p3_bytes = ColorProfile::new_display_p3().encode().expect("encode p3");
        let p3 = build_display_lut(&p3_bytes, 17).expect("p3 display lut");
        assert!(!p3.is_identity, "Display P3 must differ from sRGB");
        // Pure sRGB red (r=16, g=0, b=0) on a Display P3 screen has lower R and
        // higher G than [255, 0, 0].
        let idx = 16 * 4;
        assert!(p3.rgba[idx] < 245 && p3.rgba[idx + 1] > 20, "sRGB red on P3: {:?}", &p3.rgba[idx..idx + 4]);

        // CMYK profile must be rejected as a display profile.
        let cmyk = include_bytes!("../../../../vendor/hayro-interpret/assets/CGATS001Compat-v2-micro.icc");
        assert!(build_display_lut(cmyk, 17).is_none());
    }
}
