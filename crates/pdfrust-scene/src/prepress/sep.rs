//! Output preview: a page rasterized on the CPU into separations (one plane
//! per printing ink: Cyan, Magenta, Yellow, Black and every spot colour),
//! with overprint, through a hayro device of its own. Normal rendering does
//! not use any of this.
//!
//! What is exact and what is not (see also `Notes`):
//! * Colours in `DeviceCMYK` and `ICCBased` CMYK go to the process plates as
//!   the file gives them; `DeviceGray` (and gray ICC/CalGray) to Black only.
//!   `Separation` and `DeviceN` colorants go to their own plates by name
//!   (`Cyan`, `Magenta`, `Yellow`, `Black` are the process plates, `All`
//!   paints every plate of the page, `None` nothing); their tint transforms
//!   and alternate spaces are not used for the plates (only for the ink
//!   colour shown in the composite). The plates of a page are found before
//!   it is drawn, so `All` reaches spot plates that appear later on it.
//! * RGB, Lab and ICC RGB colours have no CMYK values in the file: they are
//!   converted through the output intent's CMYK profile when the document
//!   has a usable one, else with a generic formula (`cmyk.rs`).
//! * Overprint (`/OP`, `/op`, `/OPM 1` for DeviceCMYK and ICC CMYK) and
//!   knockout are applied as a separating RIP does: an overprinting object
//!   changes only the plates of its colour space. Overprinting gray changes
//!   only Black; RGB objects (converted to CMYK) and knocking-out gray knock
//!   out all process plates but not spot plates.
//! * Transparency: groups are composited per plate as the PDF model defines
//!   it in a subtractive space (isolated, non-isolated and knockout groups,
//!   group opacity, soft masks of groups, objects and images, every blend
//!   mode: the non-separable ones blend C, M and Y as the RGB of their
//!   complements, with K from the backdrop (Hue, Saturation, Color) or the
//!   source (Luminosity), and Normal on spot plates). In knockout groups an
//!   object's shape is its coverage times the clip and soft masks. Text
//!   knockout (`/TK`, default on): the transparent glyphs of one text object
//!   are drawn in a knockout group of their own (overlapping glyphs do not
//!   darken each other); with `/TK false` they composite one over the
//!   other. Luminosity masks are computed in the
//!   mask group's `/CS` (gray, CMYK, else hayro's RGB).
//! * Soft proofing (`proof.rs`): with [`SepCache::set_output`] RGB, Lab and
//!   ICC colours go to CMYK through a chosen profile and intent, and the
//!   pixels whose colour was out of its gamut are recorded.
//! * Images are sampled at pixel centres (nearest sample); large JPEGs are
//!   read at 1/8 resolution (their DC image) when that is not coarser than
//!   the preview, or when they exceed `FULL_DECODE_MAX_PIXELS`.
//! * Shadings are evaluated per pixel in their own colour space, inside
//!   their `/BBox`, with their `/Background` outside their geometry (shading
//!   patterns only, as specified); tiling patterns are drawn copy by copy (at
//!   most `MAX_TILING_COPIES`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use hayro_interpret::color::{Color, ColorSpace, ColorSpaceInfo, ImageComponents, Overprint};
use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::hayro_syntax::object::{Name, Object};
use hayro_interpret::pattern::{Pattern, ShadingPattern};
use hayro_interpret::shading::ShadingType;
use hayro_interpret::{
    BlendMode, CacheKey, ClipPath, Device, DrawMode, DrawProps, FillRule, GroupAttributes, Image, ImageDrawProps, MaskType,
    Paint, SoftMask, StrokeProps,
};
use pdfrust_core::kurbo::{self, Affine, BezPath, Point, Rect};

use super::cmyk::RgbToCmyk;
use super::raster::{Coverage, IRect, Rasterizer};

/// Plate indices of the process inks.
pub const CYAN: usize = 0;
pub const MAGENTA: usize = 1;
pub const YELLOW: usize = 2;
pub const BLACK: usize = 3;

/// Images above this many pixels are read at 1/8 resolution where possible.
const FULL_DECODE_MAX_PIXELS: u64 = 64 << 20;
/// Bytes of converted images kept between renders of one document.
const IMAGE_CACHE_BYTES: usize = 384 << 20;
/// Copies of one tiling pattern drawn at most.
const MAX_TILING_COPIES: usize = 4096;
/// Soft masks inside soft masks, at most.
const MAX_MASK_DEPTH: u32 = 6;
/// Rendered soft masks kept during one render.
const MAX_CACHED_MASKS: usize = 24;
/// Distinguishes luminance conversions of images (soft masks) in the cache.
const LUMA_KEY: u128 = 0x6c75_6d69_6e61_6e63_6520_6d61_736b_7321;

/// One printing plate.
#[derive(Debug, Clone, PartialEq)]
pub struct PlateInfo {
    pub name: String,
    /// `Some(0..4)` for Cyan, Magenta, Yellow, Black.
    pub process: Option<usize>,
    /// What 100 % of the ink looks like (sRGB), for the composite.
    pub rgb: [u8; 3],
    /// For a spot colour: its alternate colour at sampled tints (the tint
    /// transform of the colour space that named it), for soft proofing.
    pub alternate: Option<SpotAlternate>,
}

/// The colour space of a spot colour's alternate values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AltSpace {
    /// One component, 0..1 (1 = white).
    Gray,
    /// sRGB 0..1 (RGB, CalRGB and ICC RGB alternates, as hayro shows them).
    Rgb,
    /// C, M, Y, K 0..1 (DeviceCMYK and ICC CMYK alternates).
    Cmyk,
    /// CIE Lab (L 0..100), assumed D50.
    Lab,
}

/// A spot colour's alternate colour at tints `0, 1/16, ..., 1`.
#[derive(Debug, Clone, PartialEq)]
pub struct SpotAlternate {
    pub space: AltSpace,
    /// 17 samples; unused components are 0.
    pub samples: Vec<[f32; 4]>,
}

impl SpotAlternate {
    pub const STEPS: usize = 16;

    /// The alternate colour at tint `t` (0..1), linearly interpolated.
    pub fn at(&self, t: f32) -> [f32; 4] {
        let n = self.samples.len();
        if n == 0 {
            return [0.0; 4];
        }
        let x = t.clamp(0.0, 1.0) * (n - 1) as f32;
        let i = (x.floor() as usize).min(n - 1);
        let j = (i + 1).min(n - 1);
        let f = x - i as f32;
        let (a, b) = (self.samples[i], self.samples[j]);
        std::array::from_fn(|k| a[k] + (b[k] - a[k]) * f)
    }
}

/// The alternate of colorant `index` (of `n`) of a Separation or DeviceN
/// space.
fn spot_alternate(cs: &ColorSpace, index: usize, n: usize) -> Option<SpotAlternate> {
    let mut samples = Vec::with_capacity(SpotAlternate::STEPS + 1);
    let mut space = None;
    for s in 0..=SpotAlternate::STEPS {
        let mut input = vec![0.0f32; n.max(1)];
        input[index] = s as f32 / SpotAlternate::STEPS as f32;
        let (alt, v) = cs.tint_to_alternate(&input)?;
        let get = |i: usize| v.get(i).copied().unwrap_or(0.0);
        let (sp, c) = match alt.info() {
            ColorSpaceInfo::DeviceGray | ColorSpaceInfo::CalGray | ColorSpaceInfo::IccBased { components: 1, .. } => {
                (AltSpace::Gray, [get(0).clamp(0.0, 1.0), 0.0, 0.0, 0.0])
            }
            ColorSpaceInfo::DeviceCmyk | ColorSpaceInfo::IccBased { components: 4, .. } => {
                (AltSpace::Cmyk, [get(0), get(1), get(2), get(3)].map(|x| x.clamp(0.0, 1.0)))
            }
            ColorSpaceInfo::Lab | ColorSpaceInfo::IccBased { lab: true, .. } => (AltSpace::Lab, [get(0), get(1), get(2), 0.0]),
            ColorSpaceInfo::DeviceRgb => (AltSpace::Rgb, [get(0), get(1), get(2), 0.0].map(|x| x.clamp(0.0, 1.0))),
            _ => {
                let rgb = alt.to_rgb(&v);
                (AltSpace::Rgb, [rgb[0], rgb[1], rgb[2], 0.0])
            }
        };
        if space.is_some_and(|x| x != sp) {
            return None;
        }
        space = Some(sp);
        samples.push(c);
    }
    Some(SpotAlternate { space: space?, samples })
}

/// Simplifications the preview of a page needed (all `false`: exact in the
/// sense of the module documentation).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Notes {
    /// RGB/Lab/ICC RGB colours were converted to CMYK.
    pub rgb_converted: bool,
    /// ... through the output intent profile (else by the generic formula).
    pub rgb_profile: bool,
    /// Transparency (opacity below 1, groups, soft masks) was used.
    pub transparency: bool,
    /// Soft masks could not all be applied (nested too deeply).
    pub soft_mask: bool,
    /// Non-separable blend modes (Hue, Saturation, Color, Luminosity) were
    /// drawn as Normal.
    pub blend_modes: bool,
    /// Knockout groups were composited as normal groups.
    pub knockout: bool,
    /// Some images were read at reduced resolution.
    pub reduced_images: bool,
    /// Some images could not be decoded.
    pub missing_images: bool,
    /// A tiling pattern had more copies than drawn.
    pub tiling_capped: bool,
    /// Stencil masks painted with a pattern were drawn in black (unused:
    /// they are drawn with their pattern now).
    pub pattern_stencil: bool,
    /// Something overprinted.
    pub overprint: bool,
    /// The render was cancelled (the planes are incomplete).
    pub cancelled: bool,
}

impl Notes {
    fn merge(&mut self, o: &Notes) {
        self.rgb_converted |= o.rgb_converted;
        self.rgb_profile |= o.rgb_profile;
        self.transparency |= o.transparency;
        self.soft_mask |= o.soft_mask;
        self.blend_modes |= o.blend_modes;
        self.knockout |= o.knockout;
        self.reduced_images |= o.reduced_images;
        self.missing_images |= o.missing_images;
        self.tiling_capped |= o.tiling_capped;
        self.cancelled |= o.cancelled;
    }
}

/// The plates of a page region.
#[derive(Debug, Clone)]
pub struct Separations {
    pub page: usize,
    /// The region of the page (page space) the planes cover.
    pub region: Rect,
    /// Pixels per page-space unit.
    pub scale: f64,
    pub width: u32,
    pub height: u32,
    pub plates: Vec<PlateInfo>,
    /// One plane per plate, `width * height`, 0..=255 for 0..100 % ink.
    pub planes: Vec<Vec<u8>>,
    pub notes: Notes,
    /// The largest total area coverage of the region, percent (computed
    /// once, when the planes are made).
    pub tac_max: f32,
    /// With gamut checks (see [`SepCache::set_output`]): 255 where the
    /// topmost colour came from an RGB, Lab or ICC source the output
    /// profile cannot reproduce, `width * height`; `None` without checks.
    pub gamut: Option<Vec<u8>>,
}

impl Separations {
    /// The pixel of page point `p`, if inside.
    pub fn pixel_at(&self, p: Point) -> Option<(u32, u32)> {
        let x = ((p.x - self.region.x0) * self.scale).floor();
        let y = ((p.y - self.region.y0) * self.scale).floor();
        (x >= 0.0 && y >= 0.0 && x < self.width as f64 && y < self.height as f64).then_some((x as u32, y as u32))
    }

    /// The ink of every plate at page point `p`, 0..1.
    pub fn values_at(&self, p: Point) -> Option<Vec<f32>> {
        let (x, y) = self.pixel_at(p)?;
        let i = y as usize * self.width as usize + x as usize;
        Some(self.planes.iter().map(|pl| pl.get(i).copied().unwrap_or(0) as f32 / 255.0).collect())
    }

    /// Total area coverage at page point `p`: the sum of all plates, in
    /// percent.
    pub fn tac_at(&self, p: Point) -> Option<f32> {
        Some(self.values_at(p)?.iter().sum::<f32>() * 100.0)
    }

    /// The largest total area coverage of the region, percent (cached).
    pub fn max_tac(&self) -> f32 {
        self.tac_max
    }

    /// The largest total area coverage of `planes`, percent (a scan of
    /// every pixel of every plane).
    pub fn compute_max_tac(planes: &[Vec<u8>], pixels: usize) -> f32 {
        let mut sums = vec![0u32; pixels];
        for p in planes {
            for (s, v) in sums.iter_mut().zip(p) {
                *s += *v as u32;
            }
        }
        sums.into_iter().max().unwrap_or(0) as f32 * 100.0 / 255.0
    }

    /// An RGBA8 image (opaque) of the plates in `shown` (by index): the
    /// inks multiplied over white paper, or, when `gray` and exactly one
    /// plate is shown, that plate as black ink. Pixels whose total coverage
    /// (all plates) exceeds `tac_limit` percent are marked.
    ///
    /// The ink mixing runs eight pixels at a time with AVX2 when the
    /// processor has it (selected at run time; the same operations in the
    /// same order, so the result is the same bit for bit as the scalar loop,
    /// [`Separations::render_rgba_scalar`]).
    pub fn render_rgba(&self, shown: &[bool], gray: bool, tac_limit: Option<f32>) -> Vec<u8> {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") {
            return self.render_rgba_with(shown, gray, tac_limit, true);
        }
        self.render_rgba_with(shown, gray, tac_limit, false)
    }

    /// [`Separations::render_rgba`] without SIMD (the reference the AVX2
    /// path is tested against).
    pub fn render_rgba_scalar(&self, shown: &[bool], gray: bool, tac_limit: Option<f32>) -> Vec<u8> {
        self.render_rgba_with(shown, gray, tac_limit, false)
    }

    fn render_rgba_with(&self, shown: &[bool], gray: bool, tac_limit: Option<f32>, simd: bool) -> Vec<u8> {
        let n = self.width as usize * self.height as usize;
        let mut out = vec![255u8; n * 4];
        let visible: Vec<usize> = (0..self.planes.len()).filter(|&i| shown.get(i).copied().unwrap_or(true)).collect();
        let single_gray = gray && visible.len() == 1;
        let inks: Vec<[f32; 3]> = self
            .plates
            .iter()
            .map(|p| [p.rgb[0] as f32 / 255.0, p.rgb[1] as f32 / 255.0, p.rgb[2] as f32 / 255.0])
            .collect();
        let limit = tac_limit.map(|l| (l / 100.0 * 255.0).round() as u32);
        // Pixels before `done` are mixed already (AVX2, whole groups of 8).
        let mut done = 0;
        #[cfg(target_arch = "x86_64")]
        if simd && !single_gray && self.planes.iter().all(|p| p.len() >= n) {
            let planes: Vec<(&[u8], [f32; 3])> =
                visible.iter().map(|&p| (&self.planes[p][..n], inks.get(p).copied().unwrap_or([0.5; 3]))).collect();
            // SAFETY: AVX2 is available (checked by the caller); every
            // plane holds at least `n` samples and `out` 4 * `n` bytes.
            done = unsafe { mix_avx2(&planes, &mut out, n) };
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = simd;
        for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if single_gray {
                let v = 255 - self.planes[visible[0]][i];
                *px = [v, v, v, 255];
            } else if i >= done {
                let mut c = [1.0f32; 3];
                for &p in &visible {
                    let t = self.planes[p][i] as f32 / 255.0;
                    if t > 0.0 {
                        let ink = inks.get(p).copied().unwrap_or([0.5; 3]);
                        for k in 0..3 {
                            c[k] *= 1.0 - t * (1.0 - ink[k]);
                        }
                    }
                }
                *px = [(c[0] * 255.0 + 0.5) as u8, (c[1] * 255.0 + 0.5) as u8, (c[2] * 255.0 + 0.5) as u8, 255];
            }
            if let Some(l) = limit {
                let s: u32 = self.planes.iter().map(|p| p[i] as u32).sum();
                if s > l {
                    // Diagonal stripes of a colour no ink mix gives, so the
                    // marked area cannot be mistaken for an ink colour.
                    let (x, y) = (i % self.width as usize, i / self.width as usize);
                    *px = if (x + y) / 4 % 2 == 0 { [255, 0, 255, 255] } else { [px[0] / 4 + 190, px[1] / 4, px[2] / 4 + 190, 255] };
                }
            }
        }
        out
    }
}

/// The ink mixing of [`Separations::render_rgba`] for the first `n / 8 * 8`
/// pixels, eight at a time: each visible plane `(samples, ink)` multiplies
/// the paper white by `1 - t * (1 - ink)` per channel (`t` = sample / 255),
/// then `(c * 255 + 0.5)` truncated, alpha 255. The scalar loop's
/// operations in its order (no fused multiply-add; a zero sample gives a
/// factor of exactly 1, as the scalar loop's skip does). Returns the number
/// of pixels written.
///
/// # Safety
/// The processor must have AVX2; every plane must hold at least `n`
/// samples and `out` at least `4 * n` bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mix_avx2(planes: &[(&[u8], [f32; 3])], out: &mut [u8], n: usize) -> usize {
    use std::arch::x86_64::*;
    let groups = n / 8;
    let one = _mm256_set1_ps(1.0);
    let k255 = _mm256_set1_ps(255.0);
    let half = _mm256_set1_ps(0.5);
    // 1 - ink per plane and channel (as the scalar loop computes it).
    let mut inv: Vec<[__m256; 3]> = Vec::with_capacity(planes.len());
    for (_, ink) in planes {
        inv.push([_mm256_set1_ps(1.0 - ink[0]), _mm256_set1_ps(1.0 - ink[1]), _mm256_set1_ps(1.0 - ink[2])]);
    }
    for g in 0..groups {
        let i = g * 8;
        let mut c = [one; 3];
        for (pi, (samples, _)) in planes.iter().enumerate() {
            // SAFETY: `i + 8 <= n <= samples.len()`.
            let bytes = unsafe { _mm_loadl_epi64(samples.as_ptr().add(i) as *const __m128i) };
            let t = _mm256_div_ps(_mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(bytes)), k255);
            for k in 0..3 {
                c[k] = _mm256_mul_ps(c[k], _mm256_sub_ps(one, _mm256_mul_ps(t, inv[pi][k])));
            }
        }
        let mut lanes = [[0i32; 8]; 3];
        for k in 0..3 {
            let v = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(c[k], k255), half));
            // SAFETY: an array of eight i32.
            unsafe { _mm256_storeu_si256(lanes[k].as_mut_ptr() as *mut __m256i, v) };
        }
        let px = &mut out[i * 4..i * 4 + 32];
        for j in 0..8 {
            px[j * 4] = lanes[0][j].clamp(0, 255) as u8;
            px[j * 4 + 1] = lanes[1][j].clamp(0, 255) as u8;
            px[j * 4 + 2] = lanes[2][j].clamp(0, 255) as u8;
            px[j * 4 + 3] = 255;
        }
    }
    groups * 8
}

/// A request for [`crate::Document::separations`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SepRequest {
    pub page: usize,
    /// Region of the page in page space (clipped to the page).
    pub region: Rect,
    /// Pixels per page-space unit.
    pub scale: f64,
    /// Upper bound on the pixels; the scale is lowered to fit.
    pub max_pixels: u64,
}

/// An image converted to plate values (cached per document).
struct PlateImage {
    width: u32,
    height: u32,
    /// Plates the image paints; empty with `nothing`.
    plates: Vec<u16>,
    /// One plane per entry of `plates`, `width * height`.
    data: Vec<Vec<u8>>,
    alpha: Option<(Vec<u8>, u32, u32)>,
    nothing: bool,
    reduced: bool,
    rgb_converted: bool,
    /// With gamut checks: 255 for out-of-gamut samples, `width * height`.
    oog: Option<Vec<u8>>,
}

impl PlateImage {
    fn bytes(&self) -> usize {
        self.data.iter().map(Vec::len).sum::<usize>()
            + self.alpha.as_ref().map_or(0, |a| a.0.len())
            + self.oog.as_ref().map_or(0, Vec::len)
    }
}

/// How RGB, Lab and ICC colours reach the output CMYK (see
/// [`SepCache::set_output`]).
#[derive(Debug, Clone, PartialEq)]
pub struct OutputSettings {
    /// The CMYK output profile (ICC data); `None`: the document's output
    /// intent, else the generic conversion.
    pub profile: Option<Arc<[u8]>>,
    pub intent: super::cmyk::ProofIntent,
    /// Black point compensation (with relative colorimetric).
    pub black_point_compensation: bool,
    /// Record which pixels come from colours out of the profile's gamut
    /// ([`Separations::gamut`]).
    pub gamut_check: bool,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self { profile: None, intent: super::cmyk::ProofIntent::Perceptual, black_point_compensation: false, gamut_check: false }
    }
}

/// What persists between renders of one document: the plates found so far
/// (so plate indices stay the same), converted images and the RGB to CMYK
/// conversion.
pub struct SepCache {
    plates: Vec<PlateInfo>,
    /// `false` while a plate's ink colour is a placeholder (found in an
    /// image dictionary before its colour space was read).
    rgb_known: Vec<bool>,
    images: HashMap<(u128, bool), Arc<PlateImage>>,
    order: Vec<(u128, bool)>,
    bytes: usize,
    converter: Option<Arc<RgbToCmyk>>,
    /// Pages whose plates were looked for.
    scanned: HashSet<usize>,
    output: OutputSettings,
}

impl Default for SepCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SepCache {
    pub fn new() -> Self {
        let cmyk = ColorSpace::new_device_cmyk();
        let process = |i: usize, name: &str| {
            let mut c = [0.0f32; 4];
            c[i] = 1.0;
            PlateInfo { name: name.to_owned(), process: Some(i), rgb: rgb8(cmyk.to_rgb(&c)), alternate: None }
        };
        Self {
            plates: vec![process(CYAN, "Cyan"), process(MAGENTA, "Magenta"), process(YELLOW, "Yellow"), process(BLACK, "Black")],
            rgb_known: vec![true; 4],
            images: HashMap::new(),
            order: Vec::new(),
            bytes: 0,
            converter: None,
            scanned: HashSet::new(),
            output: OutputSettings::default(),
        }
    }

    pub fn plates(&self) -> &[PlateInfo] {
        &self.plates
    }

    /// The output conversion in use.
    pub fn output(&self) -> &OutputSettings {
        &self.output
    }

    /// Convert RGB, Lab and ICC colours with these settings from now on
    /// (the output profile, rendering intent, black point compensation and
    /// gamut checks of a soft proof). Converted images are dropped when
    /// the settings change; the plates stay.
    pub fn set_output(&mut self, settings: OutputSettings) {
        if settings == self.output {
            return;
        }
        self.output = settings;
        self.converter = None;
        self.images.clear();
        self.order.clear();
        self.bytes = 0;
    }

    /// Make the converter for the current settings; `intent_profile` is
    /// the document's output intent profile (used without a profile of
    /// the settings' own).
    pub(crate) fn make_converter(&mut self, intent_profile: Option<Vec<u8>>) {
        let o = &self.output;
        let data: Option<Vec<u8>> = o.profile.as_ref().map(|p| p.to_vec()).or(intent_profile);
        let conv = data
            .and_then(|p| RgbToCmyk::from_profile_with(&p, o.intent, o.black_point_compensation, o.gamut_check))
            .unwrap_or_else(RgbToCmyk::generic);
        self.converter = Some(Arc::new(conv));
    }

    fn checks_gamut(&self) -> bool {
        self.converter.as_ref().is_some_and(|c| c.checks_gamut())
    }

    /// The RGB to CMYK conversion is set (once per document).
    pub(crate) fn has_converter(&self) -> bool {
        self.converter.is_some()
    }

    fn converter(&mut self) -> Arc<RgbToCmyk> {
        self.converter.get_or_insert_with(|| Arc::new(RgbToCmyk::generic())).clone()
    }

    /// Whether page `page` still needs its plates looked for (and marks it).
    pub(crate) fn first_scan(&mut self, page: usize) -> bool {
        self.scanned.insert(page)
    }

    /// The plate of colorant `name` (registered with ink colour `rgb` if new).
    fn plate(&mut self, name: &str, rgb: impl FnOnce() -> [u8; 3], alt: impl FnOnce() -> Option<SpotAlternate>) -> Target {
        match name {
            "None" => return Target::Skip,
            "All" => return Target::All,
            "Cyan" => return Target::Plate(CYAN as u16),
            "Magenta" => return Target::Plate(MAGENTA as u16),
            "Yellow" => return Target::Plate(YELLOW as u16),
            "Black" => return Target::Plate(BLACK as u16),
            _ => {}
        }
        if let Some(i) = self.plates.iter().position(|p| p.name == name) {
            if !self.rgb_known[i] {
                self.plates[i].rgb = rgb();
                self.plates[i].alternate = alt();
                self.rgb_known[i] = true;
            }
            return Target::Plate(i as u16);
        }
        self.plates.push(PlateInfo { name: name.to_owned(), process: None, rgb: rgb(), alternate: alt() });
        self.rgb_known.push(true);
        Target::Plate((self.plates.len() - 1) as u16)
    }

    /// Register colorant `name` whose ink colour is not known yet.
    fn plate_placeholder(&mut self, name: &str) {
        if matches!(name, "None" | "All" | "Cyan" | "Magenta" | "Yellow" | "Black") || self.plates.iter().any(|p| p.name == name) {
            return;
        }
        self.plates.push(PlateInfo { name: name.to_owned(), process: None, rgb: [128, 128, 128], alternate: None });
        self.rgb_known.push(false);
    }

    fn image(&self, key: (u128, bool)) -> Option<Arc<PlateImage>> {
        self.images.get(&key).cloned()
    }

    fn store(&mut self, key: (u128, bool), img: Arc<PlateImage>) {
        self.bytes += img.bytes();
        self.images.insert(key, img);
        self.order.push(key);
        while self.bytes > IMAGE_CACHE_BYTES && self.order.len() > 1 {
            let old = self.order.remove(0);
            if let Some(i) = self.images.remove(&old) {
                self.bytes -= i.bytes();
            }
        }
    }
}

fn rgb8(c: [f32; 3]) -> [u8; 3] {
    [(c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8, (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8, (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8]
}

/// Luminance (PDF weights) of RGB 0..1.
fn luminance(c: [f32; 3]) -> f32 {
    (0.30 * c[0] + 0.59 * c[1] + 0.11 * c[2]).clamp(0.0, 1.0)
}

/// Where one colour component goes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    Plate(u16),
    /// Every plate (`All`).
    All,
    /// Nowhere (`None`).
    Skip,
}

/// How the components of a colour space reach the plates.
#[derive(Clone)]
enum Map {
    /// One component, gray: Black = 1 - gray (Black only: C, M and Y are
    /// knocked out unless the object overprints).
    Gray,
    /// Four components to C, M, Y, K (subject to `/OPM`).
    Cmyk,
    /// Converted to RGB (through hayro) and then to CMYK.
    Rgb(ColorSpace, bool, Arc<RgbToCmyk>),
    /// Colorants by name.
    Tints(Vec<Target>),
    /// Indexed: the entry's base components through the base map.
    Indexed(ColorSpace, Box<Map>),
    /// Soft mask rendering: 1 - luminosity (in the mask group's blending
    /// space) on the one plane.
    Lum(ColorSpace, LumSpace, Arc<RgbToCmyk>),
}

/// The blending colour space of a luminosity soft mask's group (`/CS`),
/// which its luminosity is computed in (ISO 32000 11.5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum LumSpace {
    Rgb,
    Gray,
    Cmyk,
}

impl LumSpace {
    fn of(cs: Option<&ColorSpace>) -> LumSpace {
        match cs.map(|c| c.info()) {
            Some(ColorSpaceInfo::DeviceGray | ColorSpaceInfo::CalGray | ColorSpaceInfo::IccBased { components: 1, .. }) => LumSpace::Gray,
            Some(ColorSpaceInfo::DeviceCmyk | ColorSpaceInfo::IccBased { components: 4, .. }) => LumSpace::Cmyk,
            _ => LumSpace::Rgb,
        }
    }
}

/// The luminosity (0..1) of components `c` of `cs` (normalized as images
/// have them, or in the space's own units) in blending space `space`: the
/// gray value in a gray group, the luminosity of the CMYK colour's RGB
/// complement in a CMYK group (colours of other spaces converted the way
/// the device spaces convert, ISO 32000 10.4), hayro's RGB otherwise.
fn lum_in(cs: &ColorSpace, c: &[f32], normalized: bool, space: LumSpace, conv: &RgbToCmyk, depth: u32) -> f32 {
    let get = |i: usize| c.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
    if space == LumSpace::Rgb || depth > 4 {
        return luminance(Map::rgb_of(cs, c, normalized));
    }
    let cmyk_lum = |k: [f32; 4]| luminance([(1.0 - k[0]) * (1.0 - k[3]), (1.0 - k[1]) * (1.0 - k[3]), (1.0 - k[2]) * (1.0 - k[3])]);
    let cmyk_gray = |k: [f32; 4]| 1.0 - (0.3 * k[0] + 0.59 * k[1] + 0.11 * k[2] + k[3]).min(1.0);
    match cs.info() {
        ColorSpaceInfo::DeviceGray | ColorSpaceInfo::CalGray | ColorSpaceInfo::IccBased { components: 1, .. } => match space {
            LumSpace::Gray => get(0),
            _ => cmyk_lum([0.0, 0.0, 0.0, 1.0 - get(0)]),
        },
        ColorSpaceInfo::DeviceCmyk | ColorSpaceInfo::IccBased { components: 4, .. } => {
            let k = [get(0), get(1), get(2), get(3)];
            if space == LumSpace::Gray { cmyk_gray(k) } else { cmyk_lum(k) }
        }
        ColorSpaceInfo::Indexed { .. } => {
            let index = if normalized { (get(0) * 255.0).round() } else { c.first().copied().unwrap_or(0.0).round() };
            match cs.indexed_entry(index.clamp(0.0, 255.0) as u8) {
                Some((base, vals)) => lum_in(&base, &vals, true, space, conv, depth + 1),
                None => 0.0,
            }
        }
        ColorSpaceInfo::Separation { .. } | ColorSpaceInfo::DeviceN { .. } => {
            let tints: Vec<f32> = if normalized { c.to_vec() } else { c.iter().map(|v| v.clamp(0.0, 1.0)).collect() };
            match cs.tint_to_alternate(&tints) {
                Some((alt, v)) => lum_in(&alt, &v, false, space, conv, depth + 1),
                None => 0.0,
            }
        }
        _ => {
            let rgb = Map::rgb_of(cs, c, normalized);
            match space {
                LumSpace::Gray => luminance(rgb),
                _ => cmyk_lum(conv.one(rgb)),
            }
        }
    }
}

/// The painted plates and values of one colour.
#[derive(Default)]
struct Ink {
    vals: Vec<(u16, f32)>,
    /// The colour space is CMYK-like (`/OPM 1` applies).
    cmyk: bool,
    /// Paints nothing at all (no knockout either).
    nothing: bool,
    rgb_converted: bool,
    /// Converted from a colour the output profile cannot reproduce.
    oog: bool,
}

impl Ink {
    fn clear(&mut self) {
        self.vals.clear();
        self.cmyk = false;
        self.nothing = false;
        self.rgb_converted = false;
        self.oog = false;
    }

    fn process(&mut self, c: [f32; 4]) {
        for (i, v) in c.into_iter().enumerate() {
            self.vals.push((i as u16, v.clamp(0.0, 1.0)));
        }
    }
}

impl Map {
    fn new(cs: &ColorSpace, cache: &mut SepCache, lum: Option<LumSpace>) -> Map {
        if let Some(space) = lum {
            return match cs.info() {
                ColorSpaceInfo::Pattern { underlying } => Map::new(&underlying, cache, lum),
                _ => Map::Lum(cs.clone(), space, cache.converter()),
            };
        }
        match cs.info() {
            ColorSpaceInfo::DeviceGray | ColorSpaceInfo::CalGray => Map::Gray,
            ColorSpaceInfo::IccBased { components: 1, .. } => Map::Gray,
            ColorSpaceInfo::DeviceCmyk | ColorSpaceInfo::IccBased { components: 4, .. } => Map::Cmyk,
            ColorSpaceInfo::DeviceRgb => Map::Rgb(cs.clone(), true, cache.converter()),
            ColorSpaceInfo::IccBased { .. } | ColorSpaceInfo::CalRgb | ColorSpaceInfo::Lab => {
                Map::Rgb(cs.clone(), false, cache.converter())
            }
            ColorSpaceInfo::Indexed { base, .. } => {
                let m = Map::new(&base, cache, None);
                Map::Indexed(cs.clone(), Box::new(m))
            }
            ColorSpaceInfo::Separation { name, .. } => {
                let t = cache.plate(&name, || rgb8(cs.to_rgb(&[1.0])), || spot_alternate(cs, 0, 1));
                Map::Tints(vec![t])
            }
            ColorSpaceInfo::DeviceN { names, .. } => {
                let n = names.len();
                let targets = names
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        cache.plate(
                            name,
                            || {
                                let mut c = vec![0.0f32; n];
                                c[i] = 1.0;
                                rgb8(cs.to_rgb(&c))
                            },
                            || spot_alternate(cs, i, n),
                        )
                    })
                    .collect();
                Map::Tints(targets)
            }
            ColorSpaceInfo::Pattern { underlying } => Map::new(&underlying, cache, None),
        }
    }

    fn is_cmyk(&self) -> bool {
        matches!(self, Map::Cmyk | Map::Gray)
    }

    /// RGB of components `c` of `cs` (normalized: 0..1 over the component
    /// ranges, as images have them).
    fn rgb_of(cs: &ColorSpace, c: &[f32], normalized: bool) -> [f32; 3] {
        if normalized {
            let bytes: Vec<u8> = c.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
            let mut o = [0u8; 3];
            match cs.convert_u8_to_rgb(&bytes, &mut o) {
                Some(()) => [o[0] as f32 / 255.0, o[1] as f32 / 255.0, o[2] as f32 / 255.0],
                None => [0.0; 3],
            }
        } else {
            cs.to_rgb(c)
        }
    }

    /// The plates and values of components `c` (in the space's own units;
    /// for `normalized`, 0..1 over its component ranges, as images have
    /// them). `plates`: the plates `All` paints.
    fn eval(&self, c: &[f32], normalized: bool, plates: usize, out: &mut Ink) {
        let get = |i: usize| c.get(i).copied().unwrap_or(0.0);
        match self {
            Map::Gray => {
                out.cmyk = true;
                out.vals.push((BLACK as u16, (1.0 - get(0)).clamp(0.0, 1.0)));
            }
            Map::Cmyk => {
                out.cmyk = true;
                out.process([get(0), get(1), get(2), get(3)]);
            }
            Map::Rgb(cs, device, conv) => {
                out.rgb_converted = true;
                let rgb = if *device { [get(0), get(1), get(2)] } else { Self::rgb_of(cs, c, normalized) };
                out.process(conv.one(rgb));
                out.oog |= conv.out_of_gamut(rgb);
            }
            Map::Tints(targets) => {
                let mut any = false;
                for (i, t) in targets.iter().enumerate() {
                    let v = get(i).clamp(0.0, 1.0);
                    match *t {
                        Target::Plate(p) => {
                            out.vals.push((p, v));
                            any = true;
                        }
                        Target::All => {
                            for p in 0..plates {
                                out.vals.push((p as u16, v));
                            }
                            any = true;
                        }
                        Target::Skip => {}
                    }
                }
                out.nothing = !any;
            }
            Map::Indexed(cs, base) => {
                let index = if normalized { (get(0) * 255.0).round() } else { get(0).round() };
                match cs.indexed_entry(index.clamp(0.0, 255.0) as u8) {
                    Some((_, vals)) => base.eval(&vals, true, plates, out),
                    None => out.process([0.0, 0.0, 0.0, 1.0]),
                }
            }
            Map::Lum(cs, space, conv) => out.vals.push((0, 1.0 - lum_in(cs, c, normalized, *space, conv, 0))),
        }
    }
}

/// The clip in effect: `None` is the whole raster.
type Clip = Option<Arc<Coverage>>;

/// Where per-pixel ink values of one drawing come from.
enum Source<'s> {
    Solid(&'s Ink),
    /// Per pixel of the op bounds: one plane per plate in `plates`.
    Varying { plates: &'s [u16], values: &'s [Vec<f32>], cmyk: bool, oog: Option<&'s [u8]> },
}

/// What a device rasterizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The plates of the page.
    Plates,
    /// The content of a soft mask: one plane, 1 - luminance.
    Luminosity,
}

/// One compositing layer: the page itself (`layers[0]`) or a transparency
/// group being drawn. Values are ink (0 = none), not premultiplied.
struct Layer {
    bounds: IRect,
    planes: Vec<Vec<f32>>,
    /// Alpha so far (the backdrop's included for non-isolated groups);
    /// `None`: opaque everywhere (the page).
    alpha: Option<Vec<f32>>,
    /// The group's own alpha, without the backdrop (non-isolated groups).
    shape: Option<Vec<f32>>,
    isolated: bool,
    opacity: f32,
    blend: BlendMode,
    mask: Option<Arc<Coverage>>,
    /// A knockout group: its initial backdrop, which every object is
    /// composited with instead of what the group drew before it.
    knockout: Option<Knockout>,
}

/// The initial backdrop of a knockout group.
struct Knockout {
    planes: Vec<Vec<f32>>,
    alpha: Vec<f32>,
}

impl Layer {
    fn backdrop_alpha(&self, li: usize) -> f32 {
        match &self.knockout {
            Some(k) => k.alpha[li],
            None => self.alpha.as_ref().map_or(1.0, |a| a[li]),
        }
    }

    /// The value objects are composited with at pixel `li` of plate `p`.
    fn backdrop(&self, p: usize, li: usize) -> f32 {
        match &self.knockout {
            Some(k) => k.planes.get(p).map_or(0.0, |pl| pl[li]),
            None => self.planes.get(p).map_or(0.0, |pl| pl[li]),
        }
    }

    /// Composite source values `cs` (per plate; `None` leaves the plate as
    /// it is) with alpha `a_s` and shape `f` at pixel `li`.
    fn put(&mut self, li: usize, a_s: f32, f: f32, cs: &[Option<f32>], blend: BlendMode) {
        let ab = self.backdrop_alpha(li);
        let ar = ab + a_s - ab * a_s;
        if !(ar > 0.0) {
            return;
        }
        let t = a_s / ar;
        let nonsep = !separable(blend);
        // Non-separable modes blend C, M and Y together (spot plates:
        // Normal), ISO 32000 11.3.5.3 / 11.7.4.2.
        let joint = if nonsep && self.planes.len() >= 4 && cs.iter().take(4).any(Option::is_some) {
            let cb4: [f32; 4] = std::array::from_fn(|p| self.backdrop(p, li));
            let cs4: [f32; 4] = std::array::from_fn(|p| cs.get(p).copied().flatten().unwrap_or(cb4[p]));
            Some(blend_cmyk(blend, cb4, cs4))
        } else {
            None
        };
        let single = self.planes.len() == 1;
        let bl = |p: usize, cb: f32, c: f32| -> f32 {
            if !nonsep {
                return blend_sub(blend, cb, c);
            }
            match joint {
                Some(j) if p < 4 => j[p],
                _ if single => {
                    // One gray channel: no hue or saturation of its own.
                    if blend == BlendMode::Luminosity { c } else { cb }
                }
                _ => c,
            }
        };
        match &self.knockout {
            None => {
                if let Some(a) = &mut self.alpha {
                    a[li] = ar;
                }
                if let Some(s) = &mut self.shape {
                    s[li] += a_s - s[li] * a_s;
                }
                for (p, c) in cs.iter().enumerate() {
                    let Some(c) = *c else { continue };
                    let Some(plane) = self.planes.get_mut(p) else { continue };
                    let cb = plane[li];
                    plane[li] = (1.0 - t) * cb + t * ((1.0 - ab) * c + ab * bl(p, cb, c));
                }
            }
            Some(_) => {
                let f = f.clamp(0.0, 1.0);
                let a_prev = self.alpha.as_ref().map_or(1.0, |a| a[li]);
                let a_new = (1.0 - f) * a_prev + f * ar;
                if let Some(a) = &mut self.alpha {
                    a[li] = a_new;
                }
                if let Some(s) = &mut self.shape {
                    s[li] = (1.0 - f) * s[li] + f * a_s;
                }
                for (p, c) in cs.iter().enumerate() {
                    let Some(c) = *c else { continue };
                    let cb0 = self.backdrop(p, li);
                    let cn = (1.0 - t) * cb0 + t * ((1.0 - ab) * c + ab * bl(p, cb0, c));
                    let Some(plane) = self.planes.get_mut(p) else { continue };
                    let prev = plane[li];
                    if a_new > 0.0 {
                        plane[li] = (((1.0 - f) * a_prev * prev + f * ar * cn) / a_new).clamp(0.0, 1.0);
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
struct LayerSpec {
    bounds: IRect,
    isolated: bool,
    knockout: bool,
    opacity: f32,
    blend: BlendMode,
    mask: Option<Arc<Coverage>>,
}

/// An entry of the transparency group stack.
enum Group {
    /// Nothing to composite: drawn straight into the layer below.
    Pass,
    /// Like `Pass`, but what the groups below add was already applied (a
    /// tiling pattern's cells).
    Seal,
    /// Fully transparent: nothing inside is drawn.
    Hidden,
    /// The group of a single object (an image): its opacity, blend mode
    /// and soft mask go to that object.
    Direct { opacity: f32, blend: BlendMode, mask: Option<Arc<Coverage>> },
    /// A group of its own layer, made when something is first drawn in it.
    Layer { spec: LayerSpec, index: Option<usize>, shrunk: bool },
}

/// What the groups between the drawing layer and an object add to it.
struct Effects {
    opacity: f32,
    blend: BlendMode,
    masks: Vec<Arc<Coverage>>,
}

pub(crate) struct SepDevice<'c> {
    dev: Affine,
    full: IRect,
    mode: Mode,
    layers: Vec<Layer>,
    groups: Vec<Group>,
    cache: &'c mut SepCache,
    clips: Vec<Clip>,
    raster: Rasterizer,
    cov: Coverage,
    alpha: Vec<f32>,
    ink: Ink,
    /// The soft mask of the object being drawn.
    obj_mask: Option<Arc<Coverage>>,
    masks: HashMap<(u128, IRect), Arc<Coverage>>,
    depth: u32,
    pub(crate) notes: Notes,
    cancel: &'c dyn Fn() -> bool,
    /// Out-of-gamut flags of the pixels of `full` (plates mode with gamut
    /// checks only).
    gamut: Option<Vec<u8>>,
    /// The opacity of the object being drawn (its alpha over it is its
    /// shape, for knockout groups).
    obj_opacity: f32,
    /// Luminosity mode: the mask group's blending space.
    lum_space: LumSpace,
    /// Inside a text object (`BT` ... `ET`).
    text_obj: bool,
    /// The knockout group of the text object's glyphs (text knockout,
    /// `/TK`) is pushed.
    text_group: bool,
}

impl<'c> SepDevice<'c> {
    pub(crate) fn new(width: u32, height: u32, dev: Affine, cache: &'c mut SepCache, cancel: &'c dyn Fn() -> bool) -> Self {
        let mut d = Self::with_bounds(IRect::new(0, 0, width as i32, height as i32), dev, cache, cancel, Mode::Plates, false);
        if d.cache.checks_gamut() {
            d.gamut = Some(vec![0; d.full.area()]);
        }
        d
    }

    /// The out-of-gamut flags (see [`Separations::gamut`]).
    pub(crate) fn take_gamut(&mut self) -> Option<Vec<u8>> {
        self.gamut.take()
    }

    fn with_bounds(full: IRect, dev: Affine, cache: &'c mut SepCache, cancel: &'c dyn Fn() -> bool, mode: Mode, transparent: bool) -> Self {
        let n = full.area();
        let nplates = match mode {
            Mode::Plates => cache.plates.len(),
            Mode::Luminosity => 1,
        };
        let root = Layer {
            bounds: full,
            planes: (0..nplates).map(|_| vec![0.0f32; n]).collect(),
            alpha: transparent.then(|| vec![0.0f32; n]),
            shape: None,
            isolated: true,
            opacity: 1.0,
            blend: BlendMode::Normal,
            mask: None,
            knockout: None,
        };
        Self {
            dev,
            full,
            mode,
            layers: vec![root],
            groups: Vec::new(),
            cache,
            clips: Vec::new(),
            raster: Rasterizer::default(),
            cov: Coverage::default(),
            alpha: Vec::new(),
            ink: Ink::default(),
            obj_mask: None,
            masks: HashMap::new(),
            depth: 0,
            notes: Notes::default(),
            cancel,
            gamut: None,
            obj_opacity: 1.0,
            lum_space: LumSpace::Rgb,
            text_obj: false,
            text_group: false,
        }
    }

    /// The plates and their planes, quantized, with the out-of-gamut flags.
    pub(crate) fn finish_all(mut self) -> (Vec<PlateInfo>, Vec<Vec<u8>>, Notes, Option<Vec<u8>>) {
        let gamut = self.take_gamut();
        let (plates, planes, notes) = self.finish_planes();
        (plates, planes, notes, gamut)
    }

    fn finish_planes(mut self) -> (Vec<PlateInfo>, Vec<Vec<u8>>, Notes) {
        while !self.groups.is_empty() {
            self.pop_group();
        }
        self.sync_planes();
        let planes = self.layers[0].planes.iter().map(|p| p.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect()).collect();
        (self.cache.plates.clone(), planes, self.notes)
    }

    /// A soft mask device's result: the mask value per pixel of `full`.
    fn mask_values(mut self, luminosity: bool) -> Vec<f32> {
        while !self.groups.is_empty() {
            self.pop_group();
        }
        let root = &self.layers[0];
        if luminosity {
            root.planes[0].iter().map(|v| (1.0 - v).clamp(0.0, 1.0)).collect()
        } else {
            root.alpha.clone().unwrap_or_else(|| vec![1.0; root.bounds.area()])
        }
    }

    fn stopped(&mut self) -> bool {
        if self.notes.cancelled {
            return true;
        }
        if (self.cancel)() {
            self.notes.cancelled = true;
        }
        self.notes.cancelled
    }

    fn nplates(&self) -> usize {
        match self.mode {
            Mode::Plates => self.cache.plates.len(),
            Mode::Luminosity => 1,
        }
    }

    /// In luminosity mode: the blending space luminosity is computed in.
    fn lum(&self) -> Option<LumSpace> {
        (self.mode == Mode::Luminosity).then_some(self.lum_space)
    }

    /// Planes for plates found since the layers were made.
    fn sync_planes(&mut self) {
        let n = self.nplates();
        for l in &mut self.layers {
            let a = l.bounds.area();
            while l.planes.len() < n {
                l.planes.push(vec![0.0; a]);
            }
            if let Some(k) = &mut l.knockout {
                while k.planes.len() < n {
                    k.planes.push(vec![0.0; a]);
                }
            }
        }
    }

    fn clip(&self) -> Clip {
        self.clips.last().cloned().flatten()
    }

    /// Bounds an op is limited to.
    fn limit(&self) -> IRect {
        match &self.clips.last() {
            Some(Some(c)) => c.bounds,
            _ => self.full,
        }
    }

    /// The blend mode objects are composited with (every mode is
    /// supported; kept as the one place to adjust them).
    fn blend_mode(&mut self, b: BlendMode) -> BlendMode {
        b
    }

    /// Make the layers of the groups drawn into, and what the groups above
    /// the drawing layer add; `None` inside a fully transparent group.
    fn target(&mut self) -> Option<Effects> {
        if self.groups.iter().any(|g| matches!(g, Group::Hidden)) {
            return None;
        }
        for gi in 0..self.groups.len() {
            let spec = match &self.groups[gi] {
                Group::Layer { spec, index: None, .. } => spec.clone(),
                _ => continue,
            };
            let i = self.alloc_layer(&spec);
            if let Group::Layer { index, .. } = &mut self.groups[gi] {
                *index = Some(i);
            }
        }
        let mut fx = Effects { opacity: 1.0, blend: BlendMode::Normal, masks: Vec::new() };
        for g in self.groups.iter().rev() {
            match g {
                Group::Layer { .. } | Group::Seal => break,
                Group::Direct { opacity, blend, mask } => {
                    fx.opacity *= opacity;
                    if fx.blend == BlendMode::Normal {
                        fx.blend = *blend;
                    }
                    if let Some(m) = mask {
                        fx.masks.push(m.clone());
                    }
                }
                Group::Pass | Group::Hidden => {}
            }
        }
        Some(fx)
    }

    fn alloc_layer(&mut self, spec: &LayerSpec) -> usize {
        self.sync_planes();
        let parent = self.layers.last().expect("root layer");
        let b = spec.bounds.intersect(&parent.bounds);
        let b = if b.is_empty() { IRect::default() } else { b };
        let n = b.area();
        let (planes, alpha, shape): (Vec<Vec<f32>>, Vec<f32>, Option<Vec<f32>>) = if spec.isolated {
            ((0..parent.planes.len()).map(|_| vec![0.0; n]).collect(), vec![0.0; n], None)
        } else {
            // The backdrop: inside a knockout group, that group's initial
            // backdrop (ISO 32000 11.4.8).
            let (src_planes, src_alpha) = match &parent.knockout {
                Some(k) => (&k.planes, Some(&k.alpha)),
                None => (&parent.planes, parent.alpha.as_ref()),
            };
            let planes = src_planes.iter().map(|pl| copy_rect(pl, parent.bounds, b)).collect();
            let alpha = match src_alpha {
                Some(a) => copy_rect(a, parent.bounds, b),
                None => vec![1.0; n],
            };
            (planes, alpha, Some(vec![0.0; n]))
        };
        let knockout = spec.knockout.then(|| Knockout { planes: planes.clone(), alpha: alpha.clone() });
        self.layers.push(Layer {
            bounds: b,
            planes,
            alpha: Some(alpha),
            shape,
            isolated: spec.isolated,
            opacity: spec.opacity,
            blend: spec.blend,
            mask: spec.mask.clone(),
            knockout,
        });
        self.layers.len() - 1
    }

    fn pop_group(&mut self) {
        let Some(g) = self.groups.pop() else { return };
        if let Group::Layer { index: Some(i), .. } = g {
            while self.layers.len() > i + 1 {
                self.merge_top();
            }
            self.merge_top();
        }
    }

    /// Composite the top layer (a finished group) onto the one below.
    fn merge_top(&mut self) {
        if self.layers.len() < 2 {
            return;
        }
        self.sync_planes();
        let l = self.layers.pop().expect("a group layer");
        let blend = self.blend_mode(l.blend);
        let b = l.bounds;
        if b.is_empty() {
            return;
        }
        let p = self.layers.last_mut().expect("root layer");
        let pb = p.bounds;
        let (lw, pw) = (b.w(), pb.w());
        let n = l.planes.len().min(p.planes.len());
        let mut cs: Vec<Option<f32>> = vec![None; n];
        for y in b.y0..b.y1 {
            for x in b.x0..b.x1 {
                let li = (y - b.y0) as usize * lw + (x - b.x0) as usize;
                let pi = (y - pb.y0) as usize * pw + (x - pb.x0) as usize;
                let ag = if l.isolated { l.alpha.as_ref().map_or(1.0, |a| a[li]) } else { l.shape.as_ref().map_or(0.0, |s| s[li]) };
                let m = l.mask.as_ref().map_or(1.0, |m| m.at(x, y));
                let a_s = ag * l.opacity * m;
                if !(a_s > 0.0) {
                    continue;
                }
                // Non-isolated: the group's colour without its backdrop
                // (the backdrop the group started from: the parent's
                // value now, or its initial backdrop in a knockout parent).
                let ab = p.backdrop_alpha(pi);
                let r = if l.isolated { 0.0 } else { ab / ag - ab };
                for (plate, c) in cs.iter_mut().enumerate() {
                    let cn = l.planes[plate][li];
                    *c = Some(if l.isolated {
                        cn
                    } else {
                        let cb = p.backdrop(plate, pi);
                        (cn + (cn - cb) * r).clamp(0.0, 1.0)
                    });
                }
                p.put(pi, a_s, ag, &cs, blend);
            }
        }
    }

    /// The rendered values of soft mask `m` over the current limit.
    fn mask_coverage(&mut self, m: &SoftMask<'_>) -> Option<Arc<Coverage>> {
        let bounds = self.limit().intersect(&self.full);
        if bounds.is_empty() {
            return Some(Arc::new(Coverage::default()));
        }
        let key = (m.cache_key(), bounds);
        if let Some(c) = self.masks.get(&key) {
            return Some(c.clone());
        }
        if self.depth >= MAX_MASK_DEPTH {
            self.notes.soft_mask = true;
            return None;
        }
        self.notes.transparency = true;
        let luminosity = m.mask_type() == MaskType::Luminosity;
        let (dev, cancel, depth) = (self.dev, self.cancel, self.depth);
        let (mut data, notes) = {
            let mut sub = SepDevice::with_bounds(bounds, dev, &mut *self.cache, cancel, Mode::Luminosity, !luminosity);
            sub.depth = depth + 1;
            if luminosity {
                // Luminosity in the group's own blending space (`/CS`).
                sub.lum_space = LumSpace::of(m.group_attributes().color_space.as_ref());
                let bc = m.background_color();
                let conv = sub.cache.converter();
                let y = lum_in(bc.color_space(), bc.components(), false, sub.lum_space, &conv, 0);
                sub.layers[0].planes[0].fill(1.0 - y);
            }
            m.interpret(&mut sub);
            let notes = sub.notes;
            (sub.mask_values(luminosity), notes)
        };
        self.notes.merge(&Notes { rgb_converted: false, rgb_profile: false, ..notes });
        if m.transfer_function().is_some() {
            let mut bytes: Vec<u8> = data.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
            m.apply_transfer_function(&mut bytes);
            for (d, b) in data.iter_mut().zip(bytes) {
                *d = b as f32 / 255.0;
            }
        }
        let c = Arc::new(Coverage { bounds, data });
        if self.masks.len() >= MAX_CACHED_MASKS {
            self.masks.clear();
        }
        self.masks.insert(key, c.clone());
        Some(c)
    }

    /// Fill `self.alpha` for the pixels of `self.cov` (coverage x clip x
    /// masks x `opacity`); `false` if nothing is left.
    fn alpha_from_cov(&mut self, opacity: f32, masks: &[Arc<Coverage>]) -> bool {
        let b = self.cov.bounds;
        if b.is_empty() || !(opacity > 0.0) {
            return false;
        }
        let clip = self.clip();
        self.alpha.clear();
        self.alpha.reserve(b.area());
        let mut any = false;
        for (j, row) in self.cov.data.chunks_exact(b.w()).enumerate() {
            let y = b.y0 + j as i32;
            for (i, &c) in row.iter().enumerate() {
                let x = b.x0 + i as i32;
                let mut a = c * opacity;
                if a > 0.0 {
                    if let Some(cl) = &clip {
                        a *= cl.at(x, y);
                    }
                    if let Some(m) = &self.obj_mask {
                        a *= m.at(x, y);
                    }
                    for m in masks {
                        a *= m.at(x, y);
                    }
                }
                any |= a > 0.0;
                self.alpha.push(a);
            }
        }
        any
    }

    /// Paint `src` with `self.alpha` over the pixels of `bounds` into the
    /// top layer.
    fn composite(&mut self, bounds: IRect, src: Source<'_>, overprint: Overprint, blend: BlendMode) {
        self.sync_planes();
        let nplates = self.nplates();
        if overprint.on {
            self.notes.overprint = true;
        }
        let blend = self.blend_mode(blend);
        let cmyk = match &src {
            Source::Solid(ink) => ink.cmyk,
            Source::Varying { cmyk, .. } => *cmyk,
        };
        let opm = overprint.on && overprint.nonzero_mode && cmyk;
        #[derive(Clone, Copy)]
        enum Ps {
            /// Overprinted: untouched.
            Keep,
            /// Knocked out (0 ink).
            Zero,
            Solid(f32),
            Var(usize),
        }
        let mut ps = vec![if overprint.on { Ps::Keep } else { Ps::Zero }; nplates];
        match &src {
            Source::Solid(ink) => {
                for &(p, v) in &ink.vals {
                    if let Some(s) = ps.get_mut(p as usize) {
                        *s = if opm && v == 0.0 { Ps::Keep } else { Ps::Solid(v) };
                    }
                }
            }
            Source::Varying { plates, .. } => {
                for (k, p) in plates.iter().enumerate() {
                    if let Some(s) = ps.get_mut(*p as usize) {
                        *s = Ps::Var(k);
                    }
                }
            }
        }
        let alpha = &self.alpha;
        let shape_div = self.obj_opacity;
        let full = self.full;
        let mut gamut = self.gamut.as_mut();
        let layer = self.layers.last_mut().expect("root layer");
        let lb = layer.bounds;
        let ob = bounds.intersect(&lb);
        if ob.is_empty() {
            return;
        }
        let (bw, lw) = (bounds.w(), lb.w());
        let (solid_oog, var_oog) = match &src {
            Source::Solid(ink) => (ink.oog, None),
            Source::Varying { oog, .. } => (false, *oog),
        };
        let mut cs: Vec<Option<f32>> = vec![None; nplates];
        for y in ob.y0..ob.y1 {
            for x in ob.x0..ob.x1 {
                let ai = (y - bounds.y0) as usize * bw + (x - bounds.x0) as usize;
                let a_s = alpha.get(ai).copied().unwrap_or(0.0);
                if !(a_s > 0.0) {
                    continue;
                }
                let li = (y - lb.y0) as usize * lw + (x - lb.x0) as usize;
                for (plate, s) in ps.iter().enumerate() {
                    cs[plate] = match *s {
                        Ps::Keep => None,
                        Ps::Zero => Some(0.0),
                        Ps::Solid(v) => Some(v),
                        Ps::Var(k) => match &src {
                            Source::Varying { values, .. } => {
                                let v = values[k][ai];
                                if opm && v == 0.0 { None } else { Some(v) }
                            }
                            _ => None,
                        },
                    };
                }
                let f = if shape_div > 0.0 { (a_s / shape_div).min(1.0) } else { 1.0 };
                layer.put(li, a_s, f, &cs, blend);
                if let Some(g) = gamut.as_deref_mut() {
                    let gi = (y - full.y0) as usize * full.w() + (x - full.x0) as usize;
                    let oog = solid_oog || var_oog.is_some_and(|o| o.get(ai).is_some_and(|v| *v > 0));
                    if let Some(px) = g.get_mut(gi) {
                        if oog && a_s >= 0.5 {
                            *px = 255;
                        } else if !oog && a_s >= 0.99 && !overprint.on {
                            *px = 0;
                        }
                    }
                }
            }
        }
    }

    /// Fill a device-space path with `paint`.
    fn fill_device(&mut self, path: &BezPath, rule: FillRule, paint: &Paint<'_>, blend: BlendMode, op: Overprint, stroke: bool) {
        if self.stopped() {
            return;
        }
        let limit = self.limit();
        let mut cov = std::mem::take(&mut self.cov);
        let ok = self.raster.fill(path, rule, limit, &mut cov);
        self.cov = cov;
        if !ok {
            return;
        }
        self.paint_cov(paint, blend, op, stroke);
    }

    /// Paint the pixels of `self.cov` with `paint`.
    fn paint_cov(&mut self, paint: &Paint<'_>, own_blend: BlendMode, pattern_op: Overprint, stroke: bool) {
        let Some(fx) = self.target() else { return };
        let blend = if own_blend != BlendMode::Normal { own_blend } else { fx.blend };
        if blend != BlendMode::Normal || !fx.masks.is_empty() || self.obj_mask.is_some() {
            self.notes.transparency = true;
        }
        let bounds = self.cov.bounds;
        match paint {
            Paint::Color(c) => {
                let opacity = c.opacity() * fx.opacity;
                if opacity < 1.0 {
                    self.notes.transparency = true;
                }
                if !self.alpha_from_cov(opacity, &fx.masks) {
                    return;
                }
                let mut ink = std::mem::take(&mut self.ink);
                self.color_ink(c, &mut ink);
                self.obj_opacity = opacity;
                if !ink.nothing {
                    self.composite(bounds, Source::Solid(&ink), c.overprint(), blend);
                }
                self.ink = ink;
            }
            Paint::Pattern(p) => match &**p {
                Pattern::Shading(sp) => {
                    let opacity = sp.opacity * fx.opacity;
                    if opacity < 1.0 {
                        self.notes.transparency = true;
                    }
                    if !self.alpha_from_cov(opacity, &fx.masks) {
                        return;
                    }
                    self.obj_opacity = opacity;
                    self.shade(sp, bounds, blend, pattern_op);
                }
                Pattern::Tiling(t) => {
                    // Clip to the filled area (with the masks in effect),
                    // then draw the cell copies as one group.
                    let mut clip = self.combined_clip();
                    if let Some(m) = &self.obj_mask {
                        mul_coverage(&mut clip, m);
                    }
                    for m in &fx.masks {
                        mul_coverage(&mut clip, m);
                    }
                    let cb = clip.bounds;
                    self.clips.push(Some(Arc::new(clip)));
                    let opacity = t.opacity * fx.opacity;
                    let blend = self.blend_mode(blend);
                    let group = if !(opacity > 0.0) {
                        Group::Hidden
                    } else if opacity < 1.0 || blend != BlendMode::Normal {
                        self.notes.transparency = true;
                        Group::Layer { spec: LayerSpec { bounds: cb, isolated: false, knockout: false, opacity, blend, mask: None }, index: None, shrunk: true }
                    } else {
                        Group::Seal
                    };
                    self.groups.push(group);
                    let saved_mask = self.obj_mask.take();
                    let area = self.dev.inverse().transform_rect_bbox(Rect::new(
                        bounds.x0 as f64,
                        bounds.y0 as f64,
                        bounds.x1 as f64,
                        bounds.y1 as f64,
                    ));
                    let m = t.matrix;
                    let (xs, ys) = (t.x_step as f64, t.y_step as f64);
                    if m.determinant().abs() > 1e-12 && xs.abs() > 1e-9 && ys.abs() > 1e-9 {
                        let pa = m.inverse().transform_rect_bbox(area);
                        let cbox = t.bbox;
                        let i0 = ((pa.x0 - cbox.x1) / xs.abs()).floor() as i64;
                        let i1 = ((pa.x1 - cbox.x0) / xs.abs()).ceil() as i64;
                        let j0 = ((pa.y0 - cbox.y1) / ys.abs()).floor() as i64;
                        let j1 = ((pa.y1 - cbox.y0) / ys.abs()).ceil() as i64;
                        let mut copies = 0usize;
                        'outer: for j in j0..=j1 {
                            for i in i0..=i1 {
                                if copies >= MAX_TILING_COPIES {
                                    self.notes.tiling_capped = true;
                                    break 'outer;
                                }
                                if self.stopped() {
                                    break 'outer;
                                }
                                copies += 1;
                                let off = Affine::translate((i as f64 * xs.abs(), j as f64 * ys.abs()));
                                // Uncoloured patterns take the stroke colour
                                // when stroked.
                                t.interpret(self, m * off, stroke);
                            }
                        }
                    }
                    self.obj_mask = saved_mask;
                    self.pop_group();
                    self.clips.pop();
                }
            },
        }
    }

    /// The current coverage multiplied by the clip, as a clip.
    fn combined_clip(&self) -> Coverage {
        let b = self.cov.bounds;
        let clip = self.clip();
        let mut data = Vec::with_capacity(b.area());
        for (j, row) in self.cov.data.chunks_exact(b.w().max(1)).enumerate() {
            let y = b.y0 + j as i32;
            for (i, &c) in row.iter().enumerate() {
                let m = clip.as_ref().map_or(1.0, |cl| cl.at(b.x0 + i as i32, y));
                data.push(c * m);
            }
        }
        Coverage { bounds: b, data }
    }

    fn color_ink(&mut self, c: &Color, ink: &mut Ink) {
        ink.clear();
        let lum = self.lum();
        let map = Map::new(c.color_space(), self.cache, lum);
        self.sync_planes();
        map.eval(c.components(), false, self.nplates(), ink);
        self.note_rgb(ink.rgb_converted);
    }

    fn note_rgb(&mut self, converted: bool) {
        if converted {
            self.notes.rgb_converted = true;
            if self.cache.converter.as_ref().is_some_and(|c| c.is_icc()) {
                self.notes.rgb_profile = true;
            }
        }
    }

    /// A shading over the pixels of `bounds` (alpha already in `self.alpha`).
    fn shade(&mut self, sp: &ShadingPattern, bounds: IRect, blend: BlendMode, overprint: Overprint) {
        let shading = &sp.shading;
        let lum = self.lum();
        let map = Map::new(&shading.color_space, self.cache, lum);
        self.sync_planes();
        let to_shading = {
            let m = self.dev * sp.matrix;
            if m.determinant().abs() < 1e-18 {
                return;
            }
            m.inverse()
        };
        let n = bounds.area();
        let bw = bounds.w();
        // `/BBox` (already in the space `sp.matrix` maps to).
        if let Some(cp) = &shading.clip_path {
            let p = self.dev * cp.clone();
            let mut bb = Coverage::default();
            if !self.raster.fill(&p, FillRule::NonZero, bounds, &mut bb) {
                return;
            }
            for j in 0..bounds.h() {
                for i in 0..bw {
                    self.alpha[j * bw + i] *= bb.at(bounds.x0 + i as i32, bounds.y0 + j as i32);
                }
            }
        }
        // Per pixel components; NaN marks "not covered by the shading".
        let ncomp = shading.color_space.num_components() as usize;
        let mut comps = vec![f32::NAN; n * ncomp.max(1)];
        let mut out = vec![0.0f32; 32];
        let eval_fn = |f: &hayro_interpret::shading::ShadingFunction, input: &[f32], out: &mut Vec<f32>| -> bool {
            let k = f.num_outputs();
            out.resize(k, 0.0);
            f.eval(input, &mut out[..k]).is_some()
        };
        match &*shading.shading_type {
            ShadingType::FunctionBased { domain, matrix, function } => {
                let inv = if matrix.determinant().abs() > 1e-18 { matrix.inverse() } else { return };
                for j in 0..bounds.h() {
                    for i in 0..bw {
                        if self.alpha[j * bw + i] <= 0.0 {
                            continue;
                        }
                        let p = inv * (to_shading * Point::new(bounds.x0 as f64 + i as f64 + 0.5, bounds.y0 as f64 + j as f64 + 0.5));
                        let (x, y) = (p.x as f32, p.y as f32);
                        if x < domain[0] || x > domain[1] || y < domain[2] || y > domain[3] {
                            continue;
                        }
                        if eval_fn(function, &[x, y], &mut out) {
                            let o = (j * bw + i) * ncomp;
                            for c in 0..ncomp {
                                comps[o + c] = out.get(c).copied().unwrap_or(0.0);
                            }
                        }
                    }
                }
            }
            ShadingType::RadialAxial { coords, domain, function, extend, axial } => {
                let [x0, y0, r0, x1, y1, r1] = coords.map(|v| v as f64);
                // Axial: x0 y0 x1 y1 are the first four entries.
                let (a0, a1) = ((x0, y0), (r0, x1));
                for j in 0..bounds.h() {
                    for i in 0..bw {
                        if self.alpha[j * bw + i] <= 0.0 {
                            continue;
                        }
                        let p = to_shading * Point::new(bounds.x0 as f64 + i as f64 + 0.5, bounds.y0 as f64 + j as f64 + 0.5);
                        let t = if *axial {
                            let (px0, py0, px1, py1) = (a0.0, a0.1, a1.0, a1.1);
                            let (dx, dy) = (px1 - px0, py1 - py0);
                            let den = dx * dx + dy * dy;
                            if den <= 0.0 {
                                continue;
                            }
                            ((p.x - px0) * dx + (p.y - py0) * dy) / den
                        } else {
                            match radial_t(p, (x0, y0, r0), (x1, y1, r1), *extend) {
                                Some(t) => t,
                                None => continue,
                            }
                        };
                        let t = if t < 0.0 {
                            if !extend[0] {
                                continue;
                            }
                            0.0
                        } else if t > 1.0 {
                            if !extend[1] {
                                continue;
                            }
                            1.0
                        } else {
                            t
                        };
                        let s = domain[0] + t as f32 * (domain[1] - domain[0]);
                        if eval_fn(function, &[s], &mut out) {
                            let o = (j * bw + i) * ncomp;
                            for c in 0..ncomp {
                                comps[o + c] = out.get(c).copied().unwrap_or(0.0);
                            }
                        }
                    }
                }
            }
            ShadingType::TriangleMesh { triangles, function } => {
                self.mesh(triangles, function.as_ref(), &to_shading, bounds, ncomp, &mut comps);
            }
            ShadingType::CoonsPatchMesh { patches, function } => {
                let mut tris = Vec::new();
                for p in patches {
                    p.to_triangles(&mut tris);
                }
                self.mesh(&tris, function.as_ref(), &to_shading, bounds, ncomp, &mut comps);
            }
            ShadingType::TensorProductPatchMesh { patches, function } => {
                let mut tris = Vec::new();
                for p in patches {
                    p.to_triangles(&mut tris);
                }
                self.mesh(&tris, function.as_ref(), &to_shading, bounds, ncomp, &mut comps);
            }
            ShadingType::Dummy => return,
        }
        // `/Background` where the shading itself paints nothing (only set
        // for shading patterns; hayro drops it for `sh`).
        let background: Option<Vec<f32>> = shading.background.as_ref().filter(|b| b.len() >= ncomp && ncomp > 0).map(|b| b[..ncomp].to_vec());
        // Components to plate values.
        let nplates = self.nplates();
        let mut ink = Ink::default();
        let mut plates: Vec<u16> = Vec::new();
        let mut values: Vec<Vec<f32>> = Vec::new();
        let mut converted = false;
        let mut oog: Option<Vec<u8>> = self.gamut.is_some().then(|| vec![0u8; n]);
        for px in 0..n {
            let c = &comps[px * ncomp..px * ncomp + ncomp];
            let c = if ncomp == 0 || c[0].is_nan() {
                match &background {
                    Some(b) if self.alpha[px] > 0.0 => b.as_slice(),
                    _ => {
                        self.alpha[px] = 0.0;
                        continue;
                    }
                }
            } else {
                c
            };
            ink.clear();
            map.eval(c, false, nplates, &mut ink);
            converted |= ink.rgb_converted;
            if ink.oog {
                if let Some(o) = &mut oog {
                    o[px] = 255;
                }
            }
            for &(p, v) in &ink.vals {
                let k = match plates.iter().position(|q| *q == p) {
                    Some(k) => k,
                    None => {
                        plates.push(p);
                        values.push(vec![0.0; n]);
                        plates.len() - 1
                    }
                };
                values[k][px] = v;
            }
        }
        self.note_rgb(converted);
        if plates.is_empty() {
            return;
        }
        let cmyk = map.is_cmyk();
        self.composite(bounds, Source::Varying { plates: &plates, values: &values, cmyk, oog: oog.as_deref() }, overprint, blend);
    }

    #[allow(clippy::too_many_arguments)]
    fn mesh(
        &self,
        triangles: &[hayro_interpret::shading::Triangle],
        function: Option<&hayro_interpret::shading::ShadingFunction>,
        to_shading: &Affine,
        bounds: IRect,
        ncomp: usize,
        comps: &mut [f32],
    ) {
        let to_dev = to_shading.inverse();
        let bw = bounds.w();
        let mut out = vec![0.0f32; 32];
        for t in triangles {
            let db = IRect::outer(to_dev.transform_rect_bbox(t.bounding_box())).intersect(&bounds);
            for y in db.y0..db.y1 {
                for x in db.x0..db.x1 {
                    let idx = (y - bounds.y0) as usize * bw + (x - bounds.x0) as usize;
                    if self.alpha[idx] <= 0.0 {
                        continue;
                    }
                    let p = *to_shading * Point::new(x as f64 + 0.5, y as f64 + 0.5);
                    if !t.contains_point(p) {
                        continue;
                    }
                    let c = t.interpolate(p);
                    let o = idx * ncomp;
                    match function {
                        Some(f) => {
                            let k = f.num_outputs();
                            out.resize(k, 0.0);
                            if f.eval(&c[..1.min(c.len())], &mut out[..k]).is_some() {
                                for i in 0..ncomp {
                                    comps[o + i] = out.get(i).copied().unwrap_or(0.0);
                                }
                            }
                        }
                        None => {
                            for i in 0..ncomp {
                                comps[o + i] = c.get(i).copied().unwrap_or(0.0);
                            }
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_path(&mut self, path: &BezPath, transform: Affine, sp: &StrokeProps, paint: &Paint<'_>, blend: BlendMode, op: Overprint) {
        let t = self.dev * transform;
        let c = t.as_coeffs();
        let scale = ((c[0] * c[3] - c[1] * c[2]).abs()).sqrt().max(1e-9);
        // ISO 32000-1 §8.4.3.2: only `0 w` is a 1-pixel device hairline;
        // non-zero strokes keep their true physical width.
        let width = if sp.line_width == 0.0 {
            1.0 / scale
        } else {
            (sp.line_width as f64).max(0.01 / scale)
        };
        let mut style = kurbo::Stroke::new(width).with_miter_limit(sp.miter_limit as f64).with_caps(sp.line_cap).with_join(sp.line_join);
        if !sp.dash_array.is_empty() {
            style = style.with_dashes(sp.dash_offset as f64, sp.dash_array.iter().map(|v| *v as f64));
        }
        let outline = kurbo::stroke(path.iter(), &style, &kurbo::StrokeOpts::default(), 0.25 / scale);
        let dev = t * outline;
        self.fill_device(&dev, FillRule::NonZero, paint, blend, op, true);
    }

    fn draw_image_raster(&mut self, r: &hayro_interpret::RasterImage<'_>, transform: Affine, overprint: Overprint) {
        let t = self.dev * transform;
        let (iw, ih) = (r.width() as f64, r.height() as f64);
        let limit = self.limit();
        let bounds = IRect::outer(t.transform_rect_bbox(Rect::new(0.0, 0.0, iw, ih))).intersect(&limit);
        if bounds.is_empty() || t.determinant().abs() < 1e-18 || !(iw > 0.0 && ih > 0.0) {
            return;
        }
        let Some(fx) = self.target() else { return };
        // Pixels of the preview across the image: is the 1/8 image enough?
        let c = t.as_coeffs();
        let across = (c[0].hypot(c[1]) * iw).max(c[2].hypot(c[3]) * ih);
        let longest = iw.max(ih);
        let huge = (iw * ih) as u64 > FULL_DECODE_MAX_PIXELS;
        let reduced = huge || (longest / 8.0) >= across;
        let lum = self.lum();
        let key = (
            match lum {
                Some(space) => r.cache_key() ^ LUMA_KEY ^ ((space as u128 + 1) << 64),
                None => r.cache_key(),
            },
            reduced,
        );
        let img = match self.cache.image(key) {
            Some(i) => i,
            None => {
                let Some(comps) = r.decode_components(reduced) else {
                    self.notes.missing_images = true;
                    return;
                };
                let img = Arc::new(self.plate_image(comps));
                self.cache.store(key, img.clone());
                img
            }
        };
        self.note_rgb(img.rgb_converted);
        if img.reduced && (longest / 8.0) < across {
            self.notes.reduced_images = true;
        }
        if img.nothing || img.plates.is_empty() || img.width == 0 || img.height == 0 {
            return;
        }
        // An empty soft mask is no mask.
        let img_alpha = img.alpha.as_ref().filter(|(d, aw, ah)| *aw > 0 && *ah > 0 && !d.is_empty());
        let inv = t.inverse();
        let clip = self.clip();
        let opacity = fx.opacity;
        if fx.opacity < 1.0 || !fx.masks.is_empty() {
            self.notes.transparency = true;
        }
        let bw = bounds.w();
        self.alpha.clear();
        self.alpha.resize(bounds.area(), 0.0);
        let mut values: Vec<Vec<f32>> = img.plates.iter().map(|_| vec![0.0; bounds.area()]).collect();
        let mut oog: Option<Vec<u8>> = img.oog.as_ref().filter(|_| self.gamut.is_some()).map(|_| vec![0u8; bounds.area()]);
        let (cw, ch) = (img.width as f64, img.height as f64);
        for j in 0..bounds.h() {
            let y = bounds.y0 + j as i32;
            for i in 0..bw {
                let x = bounds.x0 + i as i32;
                let q = inv * Point::new(x as f64 + 0.5, y as f64 + 0.5);
                if !(q.x >= 0.0 && q.y >= 0.0 && q.x < iw && q.y < ih) {
                    continue;
                }
                let mut m = clip.as_ref().map_or(1.0, |cl| cl.at(x, y));
                if let Some(om) = &self.obj_mask {
                    m *= om.at(x, y);
                }
                for mk in &fx.masks {
                    m *= mk.at(x, y);
                }
                if m <= 0.0 {
                    continue;
                }
                let (img_w, img_h) = (img.width as usize, img.height as usize);
                let u = (q.x / iw * cw - 0.5).clamp(0.0, (cw - 1.0).max(0.0));
                let v = (q.y / ih * ch - 0.5).clamp(0.0, (ch - 1.0).max(0.0));
                let x0 = (u.floor() as usize).min(img_w - 1);
                let y0 = (v.floor() as usize).min(img_h - 1);
                let x1 = (x0 + 1).min(img_w - 1);
                let y1 = (y0 + 1).min(img_h - 1);
                let fx = (u - x0 as f64) as f32;
                let fy = (v - y0 as f64) as f32;
                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;
                let (i00, i10, i01, i11) = (y0 * img_w + x0, y0 * img_w + x1, y1 * img_w + x0, y1 * img_w + x1);
                let a = match img_alpha {
                    Some((data, aw, ah)) => {
                        let (aw, ah) = (*aw as usize, *ah as usize);
                        let au = (q.x / iw * aw as f64 - 0.5).clamp(0.0, (aw as f64 - 1.0).max(0.0));
                        let av = (q.y / ih * ah as f64 - 0.5).clamp(0.0, (ah as f64 - 1.0).max(0.0));
                        let ax0 = (au.floor() as usize).min(aw - 1);
                        let ay0 = (av.floor() as usize).min(ah - 1);
                        let ax1 = (ax0 + 1).min(aw - 1);
                        let ay1 = (ay0 + 1).min(ah - 1);
                        let afx = (au - ax0 as f64) as f32;
                        let afy = (av - ay0 as f64) as f32;
                        let a00 = data.get(ay0 * aw + ax0).copied().unwrap_or(255) as f32;
                        let a10 = data.get(ay0 * aw + ax1).copied().unwrap_or(255) as f32;
                        let a01 = data.get(ay1 * aw + ax0).copied().unwrap_or(255) as f32;
                        let a11 = data.get(ay1 * aw + ax1).copied().unwrap_or(255) as f32;
                        let top = a00 * (1.0 - afx) + a10 * afx;
                        let bot = a01 * (1.0 - afx) + a11 * afx;
                        (top * (1.0 - afy) + bot * afy) / 255.0
                    }
                    None => 1.0,
                };
                let k = j * bw + i;
                self.alpha[k] = a * m * opacity;
                for (pi, plane) in img.data.iter().enumerate() {
                    let s00 = plane.get(i00).copied().unwrap_or(0) as f32;
                    let s10 = plane.get(i10).copied().unwrap_or(0) as f32;
                    let s01 = plane.get(i01).copied().unwrap_or(0) as f32;
                    let s11 = plane.get(i11).copied().unwrap_or(0) as f32;
                    values[pi][k] = (s00 * w00 + s10 * w10 + s01 * w01 + s11 * w11) / 255.0;
                }
                if let (Some(o), Some(src)) = (&mut oog, &img.oog) {
                    let sx = ((q.x / iw * cw) as usize).min(img_w - 1);
                    let sy = ((q.y / ih * ch) as usize).min(img_h - 1);
                    o[k] = src.get(sy * img_w + sx).copied().unwrap_or(0);
                }
            }
        }
        let plates = img.plates.clone();
        self.obj_opacity = opacity;
        // Images ignore `/OPM` (the nonzero mode is for vector CMYK).
        self.composite(
            bounds,
            Source::Varying { plates: &plates, values: &values, cmyk: false, oog: oog.as_deref() },
            Overprint { on: overprint.on, nonzero_mode: false },
            fx.blend,
        );
    }

    /// Convert decoded samples to plate planes.
    fn plate_image(&mut self, c: ImageComponents) -> PlateImage {
        let lum = self.lum();
        let map = Map::new(&c.color_space, self.cache, lum);
        self.sync_planes();
        let n = c.width as usize * c.height as usize;
        let mut img = PlateImage {
            width: c.width,
            height: c.height,
            plates: Vec::new(),
            data: Vec::new(),
            alpha: c.alpha,
            nothing: false,
            reduced: c.reduced,
            rgb_converted: false,
            oog: None,
        };
        let k = c.components;
        if k == 0 || c.data.len() < n * k {
            img.nothing = true;
            return img;
        }
        match &map {
            Map::Cmyk if k == 4 => {
                img.plates = vec![0, 1, 2, 3];
                img.data = (0..4).map(|p| c.data.iter().skip(p).step_by(4).copied().collect()).collect();
            }
            Map::Gray if k == 1 => {
                // Black only: C, M and Y knock out unless it overprints.
                img.plates = vec![BLACK as u16];
                img.data = vec![c.data[..n].iter().map(|v| 255 - v).collect()];
            }
            Map::Rgb(cs, _, conv) => {
                img.rgb_converted = true;
                let mut rgb = vec![0u8; n * 3];
                if cs.convert_u8_to_rgb(&c.data, &mut rgb).is_none() {
                    img.nothing = true;
                    return img;
                }
                img.plates = vec![0, 1, 2, 3];
                img.data = conv.planes(&rgb).into_iter().collect();
                img.oog = conv.out_of_gamut_many(&rgb);
            }
            Map::Lum(cs, LumSpace::Rgb, _) => {
                let mut rgb = vec![0u8; n * 3];
                if cs.convert_u8_to_rgb(&c.data, &mut rgb).is_none() {
                    img.nothing = true;
                    return img;
                }
                img.plates = vec![0];
                img.data = vec![rgb
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|p| 255 - (luminance([p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]) * 255.0 + 0.5) as u8)
                    .collect()];
            }
            _ => {
                // General: per pixel through the map, with a cache for
                // repeated samples (indexed images, flat areas).
                let nplates = self.nplates();
                let mut ink = Ink::default();
                let mut last: Option<(Vec<u8>, Vec<(u16, f32)>, bool)> = None;
                let mut comps = vec![0.0f32; k];
                let track = self.cache.checks_gamut() && !lum.is_some();
                let mut oog = track.then(|| vec![0u8; n]);
                for i in 0..n {
                    let s = &c.data[i * k..i * k + k];
                    let (vals, out) = match &last {
                        Some((key, v, o)) if key.as_slice() == s => (v.clone(), *o),
                        _ => {
                            for (d, v) in comps.iter_mut().zip(s) {
                                *d = *v as f32 / 255.0;
                            }
                            ink.clear();
                            map.eval(&comps, true, nplates, &mut ink);
                            if ink.rgb_converted {
                                img.rgb_converted = true;
                            }
                            last = Some((s.to_vec(), ink.vals.clone(), ink.oog));
                            (ink.vals.clone(), ink.oog)
                        }
                    };
                    if out {
                        if let Some(o) = &mut oog {
                            o[i] = 255;
                        }
                    }
                    for (p, v) in vals {
                        let slot = match img.plates.iter().position(|q| *q == p) {
                            Some(q) => q,
                            None => {
                                img.plates.push(p);
                                img.data.push(vec![0; n]);
                                img.plates.len() - 1
                            }
                        };
                        img.data[slot][i] = (v * 255.0 + 0.5) as u8;
                    }
                }
                img.nothing = img.plates.is_empty();
                img.oog = oog.filter(|o| o.iter().any(|v| *v > 0));
            }
        }
        img
    }

    /// The soft mask of an object, `None` without one.
    fn object_mask(&mut self, m: Option<&SoftMask<'_>>) -> Option<Arc<Coverage>> {
        m.and_then(|m| self.mask_coverage(m))
    }
}

/// `cov` multiplied by mask `m` (0 outside the mask's bounds).
fn mul_coverage(cov: &mut Coverage, m: &Coverage) {
    let b = cov.bounds;
    let w = b.w().max(1);
    for (k, v) in cov.data.iter_mut().enumerate() {
        let (x, y) = (b.x0 + (k % w) as i32, b.y0 + (k / w) as i32);
        *v *= m.at(x, y);
    }
}

/// The part `b` of plane `src` (which covers `sb`).
fn copy_rect(src: &[f32], sb: IRect, b: IRect) -> Vec<f32> {
    let mut out = Vec::with_capacity(b.area());
    let sw = sb.w();
    for y in b.y0..b.y1 {
        let row = (y - sb.y0) as usize * sw;
        let (a, e) = (row + (b.x0 - sb.x0) as usize, row + (b.x1 - sb.x0) as usize);
        out.extend_from_slice(&src[a..e]);
    }
    out
}

fn separable(b: BlendMode) -> bool {
    matches!(
        b,
        BlendMode::Normal
            | BlendMode::Multiply
            | BlendMode::Screen
            | BlendMode::Overlay
            | BlendMode::Darken
            | BlendMode::Lighten
            | BlendMode::ColorDodge
            | BlendMode::ColorBurn
            | BlendMode::HardLight
            | BlendMode::SoftLight
            | BlendMode::Difference
            | BlendMode::Exclusion
    )
}

/// A separable blend function on additive values (backdrop `b`, source `s`).
fn blend_add(mode: BlendMode, b: f32, s: f32) -> f32 {
    let screen = |b: f32, s: f32| b + s - b * s;
    let hard_light = |b: f32, s: f32| if s <= 0.5 { b * 2.0 * s } else { screen(b, 2.0 * s - 1.0) };
    match mode {
        BlendMode::Multiply => b * s,
        BlendMode::Screen => screen(b, s),
        BlendMode::Overlay => hard_light(s, b),
        BlendMode::Darken => b.min(s),
        BlendMode::Lighten => b.max(s),
        BlendMode::ColorDodge => {
            if b <= 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }
        BlendMode::ColorBurn => {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }
        BlendMode::HardLight => hard_light(b, s),
        BlendMode::SoftLight => {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.sqrt() };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }
        BlendMode::Difference => (b - s).abs(),
        BlendMode::Exclusion => b + s - 2.0 * b * s,
        _ => s,
    }
}

/// A blend function on ink values (subtractive: the PDF blend functions
/// apply to the complements).
fn blend_sub(mode: BlendMode, cb: f32, cs: f32) -> f32 {
    match mode {
        BlendMode::Normal => cs,
        BlendMode::Multiply => cb + cs - cb * cs,
        _ => 1.0 - blend_add(mode, 1.0 - cb, 1.0 - cs),
    }
    .clamp(0.0, 1.0)
}

/// A non-separable blend mode on CMYK ink values (ISO 32000 11.3.5.3):
/// C, M and Y are blended as the RGB of their complements; K is the
/// backdrop's for Hue, Saturation and Color and the source's for
/// Luminosity.
fn blend_cmyk(mode: BlendMode, cb: [f32; 4], cs: [f32; 4]) -> [f32; 4] {
    use super::color::{lum, sat, set_lum, set_sat};
    let b = [1.0 - cb[0], 1.0 - cb[1], 1.0 - cb[2]];
    let s = [1.0 - cs[0], 1.0 - cs[1], 1.0 - cs[2]];
    let (r, k) = match mode {
        BlendMode::Hue => (set_lum(set_sat(s, sat(b)), lum(b)), cb[3]),
        BlendMode::Saturation => (set_lum(set_sat(b, sat(s)), lum(b)), cb[3]),
        BlendMode::Color => (set_lum(s, lum(b)), cb[3]),
        BlendMode::Luminosity => (set_lum(b, lum(s)), cs[3]),
        _ => return cs,
    };
    [(1.0 - r[0]).clamp(0.0, 1.0), (1.0 - r[1]).clamp(0.0, 1.0), (1.0 - r[2]).clamp(0.0, 1.0), k]
}

/// The parameter of a radial shading at `p` (the largest `s` whose circle
/// passes through `p` with a non-negative radius), unclamped.
fn radial_t(p: Point, c0: (f64, f64, f64), c1: (f64, f64, f64), extend: [bool; 2]) -> Option<f64> {
    let (cdx, cdy, dr) = (c1.0 - c0.0, c1.1 - c0.1, c1.2 - c0.2);
    let (pdx, pdy) = (p.x - c0.0, p.y - c0.1);
    let a = cdx * cdx + cdy * cdy - dr * dr;
    let b = pdx * cdx + pdy * cdy + c0.2 * dr;
    let c = pdx * pdx + pdy * pdy - c0.2 * c0.2;
    let ok = |s: f64| c0.2 + s * dr >= 0.0 && (s >= 0.0 || extend[0]) && (s <= 1.0 || extend[1]);
    if a.abs() < 1e-12 {
        if b.abs() < 1e-12 {
            return None;
        }
        let s = c / (2.0 * b);
        return ok(s).then_some(s);
    }
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let sq = disc.sqrt();
    let (s1, s2) = ((b + sq) / a, (b - sq) / a);
    let (hi, lo) = if s1 > s2 { (s1, s2) } else { (s2, s1) };
    if ok(hi) {
        Some(hi)
    } else if ok(lo) {
        Some(lo)
    } else {
        None
    }
}

impl<'a> Device<'a> for SepDevice<'_> {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        if matches!(draw_mode, DrawMode::Invisible) || self.stopped() {
            return;
        }
        self.obj_mask = self.object_mask(props.soft_mask.as_ref());
        let op = props.params.overprint;
        match draw_mode {
            DrawMode::Fill(rule) => {
                let p = (self.dev * props.transform) * path.clone();
                self.fill_device(&p, *rule, &props.paint, props.blend_mode, op, false);
            }
            DrawMode::Stroke(sp) => self.stroke_path(path, props.transform, sp, &props.paint, props.blend_mode, op),
            DrawMode::FillAndStroke(rule, sp) => {
                let p = (self.dev * props.transform) * path.clone();
                self.fill_device(&p, *rule, &props.paint, props.blend_mode, op, false);
                self.stroke_path(path, props.transform, sp, &props.paint, props.blend_mode, op);
            }
            DrawMode::Invisible => {}
        }
        self.obj_mask = None;
    }

    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        let limit = self.limit();
        let p = self.dev * clip_path.path.clone();
        let mut cov = std::mem::take(&mut self.cov);
        let ok = self.raster.fill(&p, clip_path.fill, limit, &mut cov);
        self.cov = cov;
        let clip = if ok {
            self.combined_clip()
        } else {
            Coverage { bounds: IRect::default(), data: Vec::new() }
        };
        // A group's layer covers its first clip (a form's `/BBox`).
        if let Some(Group::Layer { spec, index: None, shrunk }) = self.groups.last_mut() {
            if !*shrunk {
                spec.bounds = spec.bounds.intersect(&clip.bounds);
                *shrunk = true;
            }
        }
        self.clips.push(Some(Arc::new(clip)));
    }

    /// The group hayro makes around one image (fill alpha, the graphics
    /// state's soft mask and blend mode).
    fn push_transparency_group(&mut self, opacity: f32, mask: Option<SoftMask<'a>>, blend_mode: BlendMode) {
        let mask = self.object_mask(mask.as_ref());
        if opacity < 1.0 || mask.is_some() {
            self.notes.transparency = true;
        }
        let g = if !(opacity > 0.0) {
            Group::Hidden
        } else if opacity >= 1.0 && mask.is_none() && blend_mode == BlendMode::Normal {
            Group::Pass
        } else {
            Group::Direct { opacity: opacity.min(1.0), blend: blend_mode, mask }
        };
        self.groups.push(g);
    }

    /// A form XObject's transparency group.
    fn push_transparency_group_with(&mut self, opacity: f32, mask: Option<SoftMask<'a>>, blend_mode: BlendMode, group: &GroupAttributes) {
        let mask = self.object_mask(mask.as_ref());
        let g = if !(opacity > 0.0) {
            Group::Hidden
        } else if opacity >= 1.0 && mask.is_none() && blend_mode == BlendMode::Normal && !group.isolated && !group.knockout {
            // Non-isolated, opaque, Normal: the same as drawing its objects
            // directly onto the backdrop.
            Group::Pass
        } else {
            self.notes.transparency = true;
            Group::Layer {
                spec: LayerSpec {
                    bounds: self.limit(),
                    isolated: group.isolated,
                    knockout: group.knockout,
                    opacity: opacity.min(1.0),
                    blend: blend_mode,
                    mask,
                },
                index: None,
                shrunk: false,
            }
        };
        self.groups.push(g);
    }

    fn draw_glyph_run(&mut self, glyph_run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, draw_mode: &DrawMode) {
        if matches!(draw_mode, DrawMode::Invisible) || self.stopped() {
            return;
        }
        let op = props.params.overprint;
        // Text knockout (`/TK`) matters where glyphs are transparent: with
        // it (the default) the glyphs of one text object knock each other
        // out (a knockout group around the object's glyphs; within a run,
        // their outlines are filled as one shape), without it overlapping
        // glyphs composite over each other (filled one by one).
        let opacity = match &props.paint {
            Paint::Color(c) => c.opacity(),
            Paint::Pattern(p) => match &**p {
                Pattern::Shading(sp) => sp.opacity,
                _ => 1.0,
            },
        };
        let transparent = opacity < 1.0 || props.blend_mode != BlendMode::Normal || props.soft_mask.is_some();
        let knockout = props.params.text_knockout;
        if transparent && knockout && self.text_obj && !self.text_group {
            let attrs = GroupAttributes { isolated: false, knockout: true, color_space: None };
            self.push_transparency_group_with(1.0, None, BlendMode::Normal, &attrs);
            self.text_group = true;
        }
        let one_by_one = transparent && !knockout;
        let mut outlines = BezPath::new();
        let mut each: Vec<BezPath> = Vec::new();
        for g in glyph_run.glyphs() {
            match &**g {
                Glyph::Outline(o) => match draw_mode {
                    DrawMode::Fill(_) | DrawMode::FillAndStroke(..) => {
                        let t = self.dev * props.transform * g.transform();
                        if one_by_one {
                            each.push(t * o.outline());
                        } else {
                            outlines.extend((t * o.outline()).iter());
                        }
                    }
                    _ => {}
                },
                Glyph::Type3(t3) => t3.interpret(self, props.transform, g.transform(), &props.paint),
            }
        }
        self.obj_mask = self.object_mask(props.soft_mask.as_ref());
        if !outlines.elements().is_empty() {
            self.fill_device(&outlines, FillRule::NonZero, &props.paint, props.blend_mode, op, false);
        }
        for p in &each {
            if !p.elements().is_empty() {
                self.fill_device(p, FillRule::NonZero, &props.paint, props.blend_mode, op, false);
            }
        }
        if let DrawMode::Stroke(sp) | DrawMode::FillAndStroke(_, sp) = draw_mode {
            for g in glyph_run.glyphs() {
                if let Glyph::Outline(o) = &**g {
                    self.stroke_path(&o.outline(), props.transform * g.transform(), sp, &props.paint, props.blend_mode, op);
                }
            }
        }
        self.obj_mask = None;
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        if self.stopped() {
            return;
        }
        self.obj_mask = self.object_mask(props.soft_mask.as_ref());
        match image {
            Image::Raster(r) => self.draw_image_raster(&r, props.transform, props.overprint),
            Image::Stencil(st) => {
                let paint = st.paint().clone();
                let Some(luma) = st.mask().decode(None) else {
                    self.notes.missing_images = true;
                    self.obj_mask = None;
                    return;
                };
                if luma.width == 0 || luma.height == 0 {
                    self.obj_mask = None;
                    return;
                }
                let t = self.dev
                    * props.transform
                    * Affine::scale_non_uniform(luma.scale_factors.0 as f64, luma.scale_factors.1 as f64);
                let (lw, lh) = (luma.width as f64, luma.height as f64);
                let limit = self.limit();
                let bounds = IRect::outer(t.transform_rect_bbox(Rect::new(0.0, 0.0, lw, lh))).intersect(&limit);
                if bounds.is_empty() || t.determinant().abs() < 1e-18 {
                    self.obj_mask = None;
                    return;
                }
                let inv = t.inverse();
                let mut cov = Coverage { bounds, data: Vec::with_capacity(bounds.area()) };
                for y in bounds.y0..bounds.y1 {
                    for x in bounds.x0..bounds.x1 {
                        let q = inv * Point::new(x as f64 + 0.5, y as f64 + 0.5);
                        let v = if q.x >= 0.0 && q.y >= 0.0 && q.x < lw && q.y < lh {
                            luma.data.get(q.y as usize * luma.width as usize + q.x as usize).copied().unwrap_or(0) as f32 / 255.0
                        } else {
                            0.0
                        };
                        cov.data.push(v);
                    }
                }
                self.cov = cov;
                self.paint_cov(&paint, BlendMode::Normal, props.overprint, false);
            }
        }
        self.obj_mask = None;
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn pop_transparency_group(&mut self) {
        self.pop_group();
    }

    fn begin_text_object(&mut self) {
        self.end_text_object();
        self.text_obj = true;
    }

    fn end_text_object(&mut self) {
        if self.text_group {
            self.pop_group();
            self.text_group = false;
        }
        self.text_obj = false;
    }
}

// ------------------------------------------------------------ plate scan

/// Register every colorant page `page` paints with (its fills, strokes,
/// text, images, shadings and tiling pattern cells; not soft masks), in
/// page order, so `All` reaches every plate of the page.
pub(crate) fn scan_plates<'a>(
    page: &hayro_interpret::hayro_syntax::page::Page<'a>,
    ctx: &mut hayro_interpret::Context<'a>,
    cache: &mut SepCache,
) {
    let mut scan = PlateScan { cache, tilings: HashSet::new(), depth: 0 };
    hayro_interpret::interpret_page(page, ctx, &mut scan);
}

struct PlateScan<'c> {
    cache: &'c mut SepCache,
    tilings: HashSet<u128>,
    depth: u32,
}

impl PlateScan<'_> {
    fn space(&mut self, cs: &ColorSpace) {
        if matches!(
            cs.info(),
            ColorSpaceInfo::Separation { .. } | ColorSpaceInfo::DeviceN { .. } | ColorSpaceInfo::Indexed { .. } | ColorSpaceInfo::Pattern { .. }
        ) {
            let _ = Map::new(cs, self.cache, None);
        }
    }

    fn paint(&mut self, paint: &Paint<'_>) {
        match paint {
            Paint::Color(c) => self.space(c.color_space()),
            Paint::Pattern(p) => match &**p {
                Pattern::Shading(s) => {
                    let cs = s.shading.color_space.clone();
                    self.space(&cs);
                }
                Pattern::Tiling(t) => {
                    if self.depth < 8 && self.tilings.insert(t.cache_key()) {
                        self.depth += 1;
                        t.interpret(self, t.matrix, false);
                        self.depth -= 1;
                    }
                }
            },
        }
    }
}

/// The colorant names of a colour space given as a PDF object
/// (`Separation`, `DeviceN`/`NChannel`, through `Indexed` and `Pattern`).
pub(crate) fn colorant_names(o: &Object<'_>, out: &mut Vec<String>) {
    let Object::Array(a) = o else { return };
    let mut it = a.flex_iter();
    let Some(kind) = it.next::<Name<'_>>() else { return };
    match kind.as_str() {
        "Separation" => {
            if let Some(n) = it.next::<Name<'_>>() {
                out.push(n.as_str().to_owned());
            }
        }
        "DeviceN" | "NChannel" => {
            if let Some(names) = it.next::<hayro_interpret::hayro_syntax::object::Array<'_>>() {
                for n in names.iter::<Name<'_>>() {
                    out.push(n.as_str().to_owned());
                }
            }
        }
        "Indexed" | "I" | "Pattern" => {
            if let Some(base) = it.next::<Object<'_>>() {
                colorant_names(&base, out);
            }
        }
        _ => {}
    }
}

impl<'a> Device<'a> for PlateScan<'_> {
    fn draw_path(&mut self, _: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        if !matches!(mode, DrawMode::Invisible) {
            self.paint(&props.paint);
        }
    }
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        if !matches!(mode, DrawMode::Invisible) {
            self.paint(&props.paint);
        }
    }
    fn draw_image(&mut self, image: Image<'a, '_>, _: ImageDrawProps<'a>) {
        match &image {
            Image::Raster(r) => {
                let dict = r.stream().dict();
                if let Some(o) = dict.get::<Object<'_>>(b"ColorSpace").or_else(|| dict.get::<Object<'_>>(b"CS")) {
                    let mut names = Vec::new();
                    colorant_names(&o, &mut names);
                    for n in names {
                        self.cache.plate_placeholder(&n);
                    }
                }
            }
            Image::Stencil(s) => self.paint(s.paint()),
        }
    }
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}
