//! Colour of the print raster, after rendering.
//!
//! * Pure black: the page's black ink (`0 0 0 1 k`, 100 % K) is converted
//!   to RGB through the CMYK profile like every other colour, which gives a
//!   dark grey with a tint (about 35, 31, 32). Sent as such, a printer
//!   driver prints it with all four inks ("rich black", fuzzy text on
//!   misregistration) or as a dark grey. The raster is put right: every
//!   pixel on the line between that colour and white — the black, and the
//!   anti-aliased edges of black text on white — is mapped to the same mix
//!   of RGB black and white, which drivers print with black toner only.
//!   Exact greys (`R = G = B`, `0 g` / DeviceGray) are already neutral and
//!   are left alone, so the rest of the page keeps its colours.
//! * Grayscale: luminance (Rec. 601), after the black fix.

/// RGB the renderer gives 100 % K (DeviceCMYK `0 0 0 1`); measured from a
/// rendered page by `Rasterizer::calibrate`, this is the fallback.
pub const K100_FALLBACK: [u8; 3] = [35, 31, 32];

/// How far (levels) a pixel may be off the black-to-white line and still
/// count as black ink over white.
const TOLERANCE: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorFix {
    /// Map 100 % K (this colour) and its blends with white to RGB grey.
    pub black: Option<[u8; 3]>,
    pub grayscale: bool,
}

impl ColorFix {
    pub fn none() -> Self {
        ColorFix { black: None, grayscale: false }
    }

    pub fn is_none(&self) -> bool {
        self.black.is_none() && !self.grayscale
    }

    /// One RGB pixel.
    #[inline]
    pub fn pixel(&self, rgb: [u8; 3]) -> [u8; 3] {
        let mut p = rgb;
        if let Some(k) = self.black {
            if let Some(v) = black_blend(p, k) {
                p = [v, v, v];
            }
        }
        if self.grayscale {
            let y = ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114 + 500) / 1000) as u8;
            p = [y, y, y];
        }
        p
    }

    /// Fix a bottom-up 24-bit BGR DIB of `width` pixels per row, rows
    /// `stride` bytes apart.
    pub fn dib(&self, dib: &mut [u8], width: u32, stride: usize) {
        if self.is_none() {
            return;
        }
        for row in dib.chunks_exact_mut(stride) {
            for px in row[..width as usize * 3].chunks_exact_mut(3) {
                // White and exact greys are common and stay (without
                // grayscale they are left as they are anyway).
                if px[0] == px[1] && px[1] == px[2] {
                    continue;
                }
                let [r, g, b] = self.pixel([px[2], px[1], px[0]]);
                px[0] = b;
                px[1] = g;
                px[2] = r;
            }
        }
    }
}

/// If `p` is `k` blended with white (`white + a * (k - white)`), the grey
/// level of the same blend of pure black: `255 * (1 - a)`.
#[inline]
pub fn black_blend(p: [u8; 3], k: [u8; 3]) -> Option<u8> {
    if p[0] == p[1] && p[1] == p[2] {
        return None;
    }
    // The coverage from the channel with the longest way from white.
    let (mut c, mut span) = (0, 0);
    for i in 0..3 {
        let s = 255 - k[i] as i32;
        if s > span {
            (c, span) = (i, s);
        }
    }
    if span < 64 {
        return None;
    }
    let a = (255 - p[c] as i32) as f32 / span as f32;
    if !(0.0..=1.0 + TOLERANCE as f32 / span as f32).contains(&a) {
        return None;
    }
    for i in 0..3 {
        let want = 255.0 - a * (255 - k[i] as i32) as f32;
        if (want - p[i] as f32).abs() > TOLERANCE as f32 {
            return None;
        }
    }
    Some((255.0 * (1.0 - a.min(1.0))).round() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: [u8; 3] = K100_FALLBACK;

    #[test]
    fn black_ink_and_its_edges_become_neutral() {
        assert_eq!(black_blend(K, K), Some(0), "100 % K is RGB black");
        // Half covered edge pixel of black text on white.
        let half = [((255 + 35) / 2) as u8, ((255 + 31) / 2) as u8, ((255 + 32) / 2) as u8];
        assert_eq!(black_blend(half, K), Some(128));
        // Exact greys, white and colours are not touched.
        assert_eq!(black_blend([255, 255, 255], K), None);
        assert_eq!(black_blend([128, 128, 128], K), None);
        assert_eq!(black_blend([200, 30, 30], K), None);
        assert_eq!(black_blend([35, 31, 120], K), None);
        // Within rounding of the line.
        assert_eq!(black_blend([36, 31, 33], K), Some(0));
        assert_eq!(black_blend([146, 144, 143], K), Some(129));
    }

    #[test]
    fn dib_pixels_are_fixed_in_place() {
        // Two pixels, BGR, padded row of 8 bytes: K black and a red.
        let mut dib = vec![32, 31, 35, 30, 30, 200, 9, 9];
        ColorFix { black: Some(K), grayscale: false }.dib(&mut dib, 2, 8);
        assert_eq!(dib, vec![0, 0, 0, 30, 30, 200, 9, 9], "padding is not touched");
        let mut dib = vec![32, 31, 35, 30, 30, 200, 9, 9];
        ColorFix { black: Some(K), grayscale: true }.dib(&mut dib, 2, 8);
        let y = ((200 * 299 + 30 * 587 + 30 * 114 + 500) / 1000) as u8;
        assert_eq!(dib, vec![0, 0, 0, y, y, y, 9, 9]);
        let mut dib = vec![32, 31, 35];
        ColorFix::none().dib(&mut dib, 1, 3);
        assert_eq!(dib, vec![32, 31, 35]);
    }
}
