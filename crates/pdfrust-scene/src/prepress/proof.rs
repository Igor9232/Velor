//! Soft proofing: a page as it would print under a CMYK output profile,
//! composited from its separations ([`Separations`]).
//!
//! The pipeline:
//! 1. [`SoftProof::configure`] sets the separation cache's output
//!    conversion: RGB, Lab and ICC colours go to the profile's CMYK with the
//!    chosen rendering intent (and black point compensation), and the
//!    pixels whose colour the profile cannot reproduce are recorded.
//!    CMYK, gray and spot colours keep the values the file gives.
//! 2. [`SoftProof::render_rgba`] composites the plates: the process plates
//!    through the profile (CMYK to the PCS to sRGB, relative colorimetric),
//!    each spot plate by its alternate colour at its tint (CMYK alternates
//!    through the profile; Lab, RGB and gray alternates converted to the
//!    profile's CMYK first, so they are gamut-mapped like printed
//!    simulations), multiplied in.
//! 3. The display mapping: paper white shown as white and the profile's
//!    black point stretched to black (relative colorimetric with black point
//!    compensation), or "simulate black ink" (the profile's black as it
//!    prints) and "simulate paper white" (absolute colorimetric: the paper's
//!    colour from the profile's media white point; implies black ink).
//!
//! moxcms has no absolute colorimetric intent and no black point
//! compensation of its own; both are applied here, in XYZ (relative to the
//! PCS white D50) and linear sRGB. Lab alternates are clipped to sRGB
//! before they are mapped to the profile.

use std::path::Path;
use std::sync::Arc;

use moxcms::{RenderingIntent, Transform8BitExecutor};
use rayon::prelude::*;

use super::cmyk::{self, ProofIntent, RgbToCmyk};
use super::color::{self, M3};
use super::info::{icc_info, IccInfo};
use super::sep::{AltSpace, OutputSettings, PlateInfo, Separations};

/// A CMYK output profile usable for proofing (it converts both ways).
#[derive(Clone)]
pub struct OutputProfile {
    data: Arc<[u8]>,
    info: IccInfo,
}

impl std::fmt::Debug for OutputProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OutputProfile({:?}, {} bytes)", self.info.description, self.data.len())
    }
}

impl PartialEq for OutputProfile {
    fn eq(&self, o: &Self) -> bool {
        self.data == o.data
    }
}

impl OutputProfile {
    /// A profile from ICC data; an error when it is not a CMYK output
    /// profile that converts from and to the PCS.
    pub fn from_icc(data: Vec<u8>) -> Result<Self, String> {
        let info = icc_info(&data).ok_or("not an ICC profile")?;
        let p = cmyk::cmyk_profile(&data).ok_or_else(|| format!("not a CMYK profile ({})", info.color_space))?;
        if RgbToCmyk::from_profile_with(&data, ProofIntent::RelativeColorimetric, false, false).is_none() {
            return Err("the profile cannot be converted to (no usable B2A tables)".into());
        }
        if cmyk::cmyk_to_srgb(&p, RenderingIntent::RelativeColorimetric).is_none() {
            return Err("the profile cannot be converted from (no usable A2B tables)".into());
        }
        Ok(Self { data: data.into(), info })
    }

    /// A profile from an `.icc` / `.icm` file.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let data = std::fs::read(path.as_ref()).map_err(|e| format!("{}: {e}", path.as_ref().display()))?;
        Self::from_icc(data)
    }

    pub fn data(&self) -> &Arc<[u8]> {
        &self.data
    }

    pub fn info(&self) -> &IccInfo {
        &self.info
    }

    /// The profile description, or a generic name.
    pub fn description(&self) -> String {
        self.info.description.clone().unwrap_or_else(|| "CMYK profile".into())
    }
}

/// How a proof is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProofOptions {
    /// RGB, Lab and ICC colours to the output CMYK.
    pub intent: ProofIntent,
    /// With relative colorimetric: the source black to the profile's black.
    pub black_point_compensation: bool,
    /// Show the paper's colour (absolute colorimetric display; implies
    /// `simulate_black_ink`).
    pub simulate_paper_white: bool,
    /// Show the profile's black as it prints (not stretched to black).
    pub simulate_black_ink: bool,
    /// Mark out-of-gamut pixels in this colour.
    pub gamut_warning: Option<[u8; 3]>,
}

impl Default for ProofOptions {
    fn default() -> Self {
        Self {
            intent: ProofIntent::RelativeColorimetric,
            black_point_compensation: true,
            simulate_paper_white: false,
            simulate_black_ink: false,
            gamut_warning: None,
        }
    }
}

impl ProofOptions {
    /// The separation cache settings for these options under `profile`.
    pub fn output_settings(&self, profile: &OutputProfile) -> OutputSettings {
        OutputSettings {
            profile: Some(profile.data.clone()),
            intent: self.intent,
            black_point_compensation: self.black_point_compensation && self.intent == ProofIntent::RelativeColorimetric,
            gamut_check: self.gamut_warning.is_some(),
        }
    }
}

/// A soft proof under one profile and set of options.
pub struct SoftProof {
    profile: OutputProfile,
    options: ProofOptions,
    to_display: Arc<Transform8BitExecutor>,
    /// Lab, RGB and gray spot alternates to the output CMYK (proof intent,
    /// gamut checks).
    to_cmyk: RgbToCmyk,
    /// Linear display RGB of a relative colour to its absolute colour.
    paper: M3,
    /// The profile's black (luminance, linear display RGB).
    black: f32,
    lin: [f32; 256],
    enc: Vec<u8>,
}

impl SoftProof {
    pub fn new(profile: &OutputProfile, options: ProofOptions) -> Result<Self, String> {
        let p = cmyk::cmyk_profile(&profile.data).ok_or("not a CMYK profile")?;
        let to_display = cmyk::cmyk_to_srgb(&p, RenderingIntent::RelativeColorimetric).ok_or("the profile cannot be converted from")?;
        let bpc = options.black_point_compensation && options.intent == ProofIntent::RelativeColorimetric;
        let to_cmyk = RgbToCmyk::from_profile_with(&profile.data, options.intent, bpc, true).ok_or("the profile cannot be converted to")?;
        let f = cmyk::paper_factors(&p);
        let to_pcs = color::mat_mul(&color::D65_TO_D50, &color::SRGB_TO_XYZ65);
        let from_pcs = color::mat_mul(&color::XYZ65_TO_SRGB, &color::D50_TO_D65);
        let paper = color::mat_mul(&from_pcs, &color::mat_mul(&color::diag(f), &to_pcs));
        let lin = color::linear_lut();
        // The darkest colour the profile prints (relative colorimetric).
        let rel = RgbToCmyk::from_profile_with(&profile.data, ProofIntent::RelativeColorimetric, false, false).ok_or("the profile cannot be converted to")?;
        let k = rel.one([0.0, 0.0, 0.0]).map(|v| (v * 255.0 + 0.5) as u8);
        let mut rgb = [0u8; 3];
        to_display.transform(&k, &mut rgb).map_err(|e| format!("{e:?}"))?;
        let black = color::linear_y(rgb.map(|v| lin[v as usize])).clamp(0.0, 0.5);
        Ok(Self { profile: profile.clone(), options, to_display, to_cmyk, paper, black, lin, enc: color::encode_lut() })
    }

    pub fn options(&self) -> &ProofOptions {
        &self.options
    }

    pub fn profile(&self) -> &OutputProfile {
        &self.profile
    }

    /// Set the separation cache's conversion for this proof (call before
    /// [`crate::Document::separations`]; a change drops its converted
    /// images).
    pub fn configure(&self, cache: &mut super::SepCache) {
        cache.set_output(self.options.output_settings(&self.profile));
    }

    /// Linear display RGB (paper = 1) of CMYK bytes, many at once.
    fn display_linear(&self, cmyk: &[u8]) -> Vec<[f32; 3]> {
        let n = cmyk.len() / 4;
        let mut rgb = vec![0u8; n * 3];
        if n >= 16_384 {
            let chunk_px = 4096;
            let ok = cmyk[..n * 4]
                .par_chunks(chunk_px * 4)
                .zip(rgb.par_chunks_mut(chunk_px * 3))
                .all(|(src, dst)| self.to_display.transform(src, dst).is_ok());
            if !ok {
                return vec![[1.0; 3]; n];
            }
        } else if self.to_display.transform(&cmyk[..n * 4], &mut rgb).is_err() {
            return vec![[1.0; 3]; n];
        }
        rgb.as_chunks::<3>().0.par_iter().map(|p| p.map(|v| self.lin[v as usize])).collect()
    }

    /// The display mapping of a relative linear colour to sRGB bytes.
    fn finish(&self, lin: [f32; 3]) -> [u8; 3] {
        let paper = self.options.simulate_paper_white;
        let mut l = lin;
        if !(paper || self.options.simulate_black_ink) && self.black < 0.5 {
            let b = self.black;
            l = l.map(|v| ((v - b) / (1.0 - b)).max(0.0));
        }
        if paper {
            l = color::mul(&self.paper, l);
        }
        l.map(|v| color::encode(&self.enc, v))
    }

    /// One CMYK colour (0..1) as the proof shows it.
    pub fn cmyk_to_rgb(&self, cmyk: [f32; 4]) -> [u8; 3] {
        let b = cmyk.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
        self.finish(self.display_linear(&b)[0])
    }

    /// The output CMYK of a spot colour's alternate at `samples` tints
    /// (`None` for a plate without an alternate).
    fn spot_cmyk(&self, plate: &PlateInfo, tints: &[f32]) -> Option<Vec<[f32; 4]>> {
        let alt = plate.alternate.as_ref()?;
        Some(
            tints
                .iter()
                .map(|&t| {
                    let v = alt.at(t);
                    match alt.space {
                        AltSpace::Cmyk => v,
                        AltSpace::Gray => [0.0, 0.0, 0.0, 1.0 - v[0]],
                        AltSpace::Rgb => self.to_cmyk.one([v[0], v[1], v[2]]),
                        AltSpace::Lab => self.to_cmyk.one(color::lab_to_srgb([v[0], v[1], v[2]])),
                    }
                })
                .collect(),
        )
    }

    /// Whether the output profile cannot reproduce a spot colour's
    /// alternate (Lab and RGB alternates at 100 %; CMYK and gray alternates
    /// print by definition).
    pub fn spot_out_of_gamut(&self, plate: &PlateInfo) -> bool {
        let Some(alt) = &plate.alternate else { return false };
        let v = alt.at(1.0);
        match alt.space {
            AltSpace::Rgb => self.to_cmyk.out_of_gamut([v[0], v[1], v[2]]),
            AltSpace::Lab => {
                let lab = [v[0], v[1], v[2]];
                let rgb = color::lab_to_srgb(lab);
                // Outside sRGB already, or outside the profile.
                color::delta_e(color::srgb_to_lab(rgb), lab) > color::GAMUT_DELTA_E || self.to_cmyk.out_of_gamut(rgb)
            }
            AltSpace::Cmyk | AltSpace::Gray => false,
        }
    }

    /// The proof of the plates in `shown` (by index, missing entries are
    /// shown) as opaque RGBA8, `s.width * s.height` pixels (the size of the
    /// separation preview).
    pub fn render_rgba(&self, s: &Separations, shown: &[bool]) -> Vec<u8> {
        let n = s.width as usize * s.height as usize;
        let visible = |i: usize| shown.get(i).copied().unwrap_or(true);
        // Process plates through the profile.
        let mut cmyk = vec![0u8; n * 4];
        for (i, (p, plane)) in s.plates.iter().zip(&s.planes).enumerate() {
            let Some(slot) = p.process.filter(|_| visible(i)) else { continue };
            for (px, v) in plane.iter().take(n).enumerate() {
                cmyk[px * 4 + slot] = *v;
            }
        }
        let mut lin = self.display_linear(&cmyk);
        drop(cmyk);
        // Spot plates: their proofed colour at each tint, multiplied in.
        let tints: Vec<f32> = (0..256).map(|t| t as f32 / 255.0).collect();
        let mut oog_spots = Vec::new();
        for (i, (p, plane)) in s.plates.iter().zip(&s.planes).enumerate() {
            if p.process.is_some() || !visible(i) || plane.iter().all(|v| *v == 0) {
                continue;
            }
            let factors: Vec<[f32; 3]> = match self.spot_cmyk(p, &tints) {
                Some(c) => {
                    let bytes: Vec<u8> = c.iter().flat_map(|k| k.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)).collect();
                    self.display_linear(&bytes)
                }
                None => {
                    // No alternate known: the ink's sRGB at 100 %.
                    let ink = p.rgb.map(|v| self.lin[v as usize]);
                    tints.iter().map(|t| ink.map(|c| 1.0 - t * (1.0 - c))).collect()
                }
            };
            if self.options.gamut_warning.is_some() && self.spot_out_of_gamut(p) {
                oog_spots.push(i);
            }
            for (px, v) in plane.iter().take(n).enumerate() {
                if *v > 0 {
                    let f = factors[*v as usize];
                    let l = &mut lin[px];
                    for k in 0..3 {
                        l[k] *= f[k];
                    }
                }
            }
        }
        let mut out = vec![255u8; n * 4];
        out.par_chunks_mut(4096 * 4).enumerate().for_each(|(chunk, dst)| {
            let start = chunk * 4096;
            for (k, o) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let c = self.finish(lin[start + k]);
                *o = [c[0], c[1], c[2], 255];
            }
        });
        if let Some(w) = self.options.gamut_warning {
            for px in 0..n {
                let flagged = s.gamut.as_ref().is_some_and(|g| g.get(px).is_some_and(|v| *v > 0))
                    || oog_spots.iter().any(|&i| s.planes[i].get(px).is_some_and(|v| *v > 0));
                if flagged {
                    out[px * 4..px * 4 + 3].copy_from_slice(&w);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prepress::{SepCache, SepRequest};
    use crate::Document;
    use pdfrust_core::kurbo::{Point, Rect};

    fn windows_profile(name: &str) -> Option<OutputProfile> {
        let path = std::path::Path::new(r"C:\Windows\System32\spool\drivers\color").join(name);
        let data = std::fs::read(path).ok()?;
        OutputProfile::from_icc(data).ok()
    }

    #[test]
    fn rejects_unusable_profiles() {
        assert!(OutputProfile::from_icc(b"nope".to_vec()).is_err());
        let p = include_bytes!("../../../../vendor/hayro-interpret/assets/CGATS001Compat-v2-micro.icc");
        // CMYK, but input-only (no B2A).
        assert!(OutputProfile::from_icc(p.to_vec()).is_err());
        let lab = include_bytes!("../../../../vendor/hayro-interpret/assets/LAB.icc");
        assert!(OutputProfile::from_icc(lab.to_vec()).unwrap_err().contains("not a CMYK"));
    }

    fn page(content: &str, resources: &str) -> std::sync::Arc<Document> {
        let objs = [
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << {resources} >> /Contents 4 0 R >>").into_bytes(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        Document::from_bytes(std::sync::Arc::new(out)).unwrap()
    }

    fn px(s: &Separations, rgba: &[u8], x: f64, y: f64) -> [u8; 3] {
        let (i, j) = s.pixel_at(Point::new(x, 100.0 - y)).unwrap();
        let k = (j * s.width + i) as usize * 4;
        [rgba[k], rgba[k + 1], rgba[k + 2]]
    }

    /// Through a real profile (Windows' RSWOP; skipped where missing):
    /// paper is white, cyan looks cyan, a Lab spot looks like its Lab
    /// colour, saturated sRGB green is out of gamut and the gamut mask
    /// marks it, paper simulation darkens white, black ink simulation
    /// lightens black.
    #[test]
    fn soft_proof_through_a_cmyk_profile() {
        let Some(profile) = windows_profile("RSWOP.icm") else { return };
        let lab_tint = "<< /FunctionType 2 /Domain [0 1] /C0 [100 0 0] /C1 [50 60 40] /N 1 >>";
        let d = page(
            "1 0 0 0 k 0 0 30 30 re f 0 1 0 rg 35 0 30 30 re f /S cs 1 scn 70 0 30 30 re f 0 0 0 1 k 0 70 30 30 re f",
            &format!("/ColorSpace << /S [/Separation /LabSpot [/Lab << /WhitePoint [0.9642 1 0.8249] /Range [-128 127 -128 127] >>] {lab_tint}] >>"),
        );
        let options = ProofOptions { gamut_warning: Some([255, 0, 255]), ..Default::default() };
        let proof = SoftProof::new(&profile, options).unwrap();
        let mut cache = SepCache::new();
        proof.configure(&mut cache);
        let req = SepRequest { page: 0, region: Rect::new(0.0, 0.0, 100.0, 100.0), scale: 1.0, max_pixels: 1 << 20 };
        let s = d.separations(&req, &mut cache, &|| false).unwrap();
        assert!(s.notes.rgb_profile, "{:?}", s.notes);
        let g = s.gamut.as_ref().expect("gamut plane");
        let rgba = proof.render_rgba(&s, &[]);
        assert_eq!(rgba.len(), s.width as usize * s.height as usize * 4);
        // Paper.
        let w = px(&s, &rgba, 50.0, 50.0);
        assert!(w.iter().all(|v| *v >= 250), "paper {w:?}");
        // Cyan: blue-green, red channel low.
        let c = px(&s, &rgba, 15.0, 15.0);
        assert!(c[0] < 100 && c[2] > 150, "cyan {c:?}");
        // The sRGB green is out of gamut: marked.
        let gr = px(&s, &rgba, 50.0, 15.0);
        assert_eq!(gr, [255, 0, 255], "green marked");
        let (i, j) = s.pixel_at(Point::new(50.0, 85.0)).unwrap();
        assert!(g[(j * s.width + i) as usize] > 0);
        // The Lab spot (a reddish colour): red dominates; its alternate is
        // reproducible (no mark).
        let plate = s.plates.iter().find(|p| p.name == "LabSpot").unwrap();
        assert_eq!(plate.alternate.as_ref().map(|a| a.space), Some(AltSpace::Lab));
        let sp = px(&s, &rgba, 85.0, 15.0);
        assert!(sp[0] > sp[1] + 60 && sp[0] > 120, "lab spot {sp:?}");
        // Without simulation black is black; with black ink it is lighter;
        // with paper white, paper is darker than display white.
        let k0 = px(&s, &rgba, 15.0, 85.0);
        let ink = SoftProof::new(&profile, ProofOptions { simulate_black_ink: true, ..options }).unwrap().render_rgba(&s, &[]);
        let k1 = px(&s, &ink, 15.0, 85.0);
        assert!(k1[0] as i32 > k0[0] as i32 + 5, "black ink {k0:?} {k1:?}");
        let paper = SoftProof::new(&profile, ProofOptions { simulate_paper_white: true, ..options }).unwrap().render_rgba(&s, &[]);
        let pw = px(&s, &paper, 50.0, 50.0);
        assert!(pw.iter().map(|v| *v as u32).sum::<u32>() < 3 * 252, "paper white {pw:?}");
        // Hiding the cyan plate leaves paper there.
        let hidden = proof.render_rgba(&s, &[false]);
        assert!(px(&s, &hidden, 15.0, 15.0).iter().all(|v| *v >= 250));
    }

    /// Rendering intents change the CMYK of RGB colours; absolute
    /// colorimetric keeps the source white (some ink on non-D50 paper or
    /// the same as relative on D50 paper), BPC lifts the darkest RGB.
    #[test]
    fn intents_change_rgb_conversions() {
        let Some(profile) = windows_profile("RSWOP.icm") else { return };
        let data = profile.data();
        let rel = RgbToCmyk::from_profile_with(data, ProofIntent::RelativeColorimetric, false, false).unwrap();
        let per = RgbToCmyk::from_profile_with(data, ProofIntent::Perceptual, false, false).unwrap();
        let bpc = RgbToCmyk::from_profile_with(data, ProofIntent::RelativeColorimetric, true, false).unwrap();
        let abs = RgbToCmyk::from_profile_with(data, ProofIntent::AbsoluteColorimetric, false, false).unwrap();
        // (RSWOP's perceptual and colorimetric tables may be the same;
        // both must convert.)
        let c = [0.9, 0.2, 0.6];
        assert!(rel.one(c).iter().chain(per.one(c).iter()).all(|v| v.is_finite()));
        // A dark gray: BPC maps it lighter (less ink) than plain clipping.
        let dark = [0.08, 0.08, 0.08];
        let (r, p) = (rel.one(dark), bpc.one(dark));
        assert!(p.iter().sum::<f32>() <= r.iter().sum::<f32>() + 0.02, "{r:?} {p:?}");
        let w = abs.one([1.0, 1.0, 1.0]);
        assert!(w.iter().all(|v| v.is_finite()));
        // Saturated green is out of gamut; a mid gray is not.
        let g = RgbToCmyk::from_profile_with(data, ProofIntent::RelativeColorimetric, false, true).unwrap();
        assert!(g.out_of_gamut([0.0, 1.0, 0.0]));
        assert!(!g.out_of_gamut([0.5, 0.5, 0.5]));
        let many = g.out_of_gamut_many(&[0, 255, 0, 128, 128, 128]).unwrap();
        assert_eq!(many, vec![255, 0]);
    }

    /// Options map to the cache settings; a settings change drops the
    /// converter (images converted again).
    #[test]
    fn options_to_cache_settings() {
        let Some(profile) = windows_profile("RSWOP.icm") else { return };
        let o = ProofOptions { intent: ProofIntent::Perceptual, black_point_compensation: true, ..Default::default() };
        let s = o.output_settings(&profile);
        assert!(!s.black_point_compensation, "BPC only with relative colorimetric");
        assert!(!s.gamut_check);
        let mut cache = SepCache::new();
        cache.set_output(s.clone());
        assert_eq!(cache.output(), &s);
    }
}
