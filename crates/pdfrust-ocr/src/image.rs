//! 8-bit grey bitmaps and the preprocessing before recognition.

use hayro_interpret::kurbo::{Affine, Point, Rect};

/// An 8-bit grey bitmap, rows top to bottom, `width` bytes per row.
#[derive(Clone, PartialEq, Eq)]
pub struct GrayImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for GrayImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GrayImage({}x{})", self.width, self.height)
    }
}

impl GrayImage {
    /// A bitmap filled with `value`.
    pub fn new(width: u32, height: u32, value: u8) -> Self {
        Self { width, height, data: vec![value; width as usize * height as usize] }
    }

    /// `None` unless `data` has exactly `width * height` bytes.
    pub fn from_raw(width: u32, height: u32, data: Vec<u8>) -> Option<Self> {
        (data.len() == width as usize * height as usize).then_some(Self { width, height, data })
    }

    /// Grey from premultiplied RGBA8, composited on white (Rec. 601 luma).
    pub fn from_rgba_premultiplied(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        if rgba.len() != width as usize * height as usize * 4 {
            return None;
        }
        let data = rgba
            .chunks_exact(4)
            .map(|p| {
                let luma = (299 * p[0] as u32 + 587 * p[1] as u32 + 114 * p[2] as u32 + 500) / 1000;
                (luma + (255 - p[3] as u32)).min(255) as u8
            })
            .collect();
        Some(Self { width, height, data })
    }

    pub fn get(&self, x: u32, y: u32) -> u8 {
        self.data[y as usize * self.width as usize + x as usize]
    }

    pub fn set(&mut self, x: u32, y: u32, v: u8) {
        let w = self.width as usize;
        self.data[y as usize * w + x as usize] = v;
    }

    /// The part `x, y, w, h` (clamped to the bitmap).
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> GrayImage {
        let x = x.min(self.width);
        let y = y.min(self.height);
        let w = w.min(self.width - x);
        let h = h.min(self.height - y);
        let mut data = Vec::with_capacity(w as usize * h as usize);
        for row in y..y + h {
            let s = row as usize * self.width as usize + x as usize;
            data.extend_from_slice(&self.data[s..s + w as usize]);
        }
        GrayImage { width: w, height: h, data }
    }

    /// Stretch the grey levels so that the darkest 0.5 % become black and
    /// the lightest 0.5 % white (faint or greyish scans). Bitmaps with
    /// (almost) one level only are left alone.
    pub fn contrast_stretch(&mut self) {
        let n = self.data.len();
        if n == 0 {
            return;
        }
        let mut hist = [0usize; 256];
        for &v in &self.data {
            hist[v as usize] += 1;
        }
        let cut = n / 200;
        let mut acc = 0;
        let mut lo = 0usize;
        for (i, &c) in hist.iter().enumerate() {
            acc += c;
            if acc > cut {
                lo = i;
                break;
            }
        }
        acc = 0;
        let mut hi = 255usize;
        for (i, &c) in hist.iter().enumerate().rev() {
            acc += c;
            if acc > cut {
                hi = i;
                break;
            }
        }
        if hi <= lo + 16 || (lo == 0 && hi == 255) {
            return;
        }
        let range = (hi - lo) as f32;
        let mut lut = [0u8; 256];
        for (i, l) in lut.iter_mut().enumerate() {
            *l = (((i as f32 - lo as f32) / range) * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        for v in &mut self.data {
            *v = lut[*v as usize];
        }
    }

    /// This bitmap turned clockwise (as seen, y down) by `degrees` about its
    /// centre, on a canvas large enough for all of it (filled white), and
    /// the map from the new bitmap's pixel coordinates to this one's.
    pub fn rotated(&self, degrees: f64) -> (GrayImage, Affine) {
        let (w, h) = (self.width as f64, self.height as f64);
        let rot = Affine::rotate(degrees.to_radians());
        let corners = Rect::new(0.0, 0.0, w, h);
        let bounds = (rot * Affine::translate((-w / 2.0, -h / 2.0))).transform_rect_bbox(corners);
        let nw = (bounds.width() - 1e-6).ceil().max(1.0) as u32;
        let nh = (bounds.height() - 1e-6).ceil().max(1.0) as u32;
        // old -> new: centre, turn, move into the new canvas.
        let forward = Affine::translate((nw as f64 / 2.0, nh as f64 / 2.0)) * rot * Affine::translate((-w / 2.0, -h / 2.0));
        let back = forward.inverse();
        let mut out = GrayImage::new(nw, nh, 255);
        for y in 0..nh {
            for x in 0..nw {
                let p = back * Point::new(x as f64 + 0.5, y as f64 + 0.5);
                out.data[y as usize * nw as usize + x as usize] = self.sample(p.x - 0.5, p.y - 0.5);
            }
        }
        (out, back)
    }

    /// Bilinear sample at pixel-centre coordinates (white outside).
    fn sample(&self, x: f64, y: f64) -> u8 {
        let x0 = x.floor();
        let y0 = y.floor();
        let fx = (x - x0) as f32;
        let fy = (y - y0) as f32;
        let px = |xi: f64, yi: f64| -> f32 {
            if xi < 0.0 || yi < 0.0 || xi >= self.width as f64 || yi >= self.height as f64 {
                255.0
            } else {
                self.get(xi as u32, yi as u32) as f32
            }
        };
        let top = px(x0, y0) * (1.0 - fx) + px(x0 + 1.0, y0) * fx;
        let bottom = px(x0, y0 + 1.0) * (1.0 - fx) + px(x0 + 1.0, y0 + 1.0) * fx;
        (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_to_grey() {
        // White, black, half-transparent black (premultiplied: 0,0,0,128), red.
        let rgba = [255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 128, 255, 0, 0, 255];
        let g = GrayImage::from_rgba_premultiplied(4, 1, &rgba).unwrap();
        assert_eq!(g.data, vec![255, 0, 127, 76]);
        assert!(GrayImage::from_rgba_premultiplied(2, 1, &rgba).is_none());
        assert!(GrayImage::from_raw(2, 2, vec![0; 3]).is_none());
    }

    #[test]
    fn crop_clamps() {
        let mut g = GrayImage::new(4, 3, 0);
        g.set(3, 2, 9);
        let c = g.crop(2, 1, 10, 10);
        assert_eq!((c.width, c.height), (2, 2));
        assert_eq!(c.get(1, 1), 9);
        assert_eq!(g.crop(9, 9, 1, 1).data.len(), 0);
    }

    #[test]
    fn contrast_stretch_spreads_levels() {
        let mut g = GrayImage::from_raw(4, 1, vec![100, 120, 140, 160]).unwrap();
        g.contrast_stretch();
        assert_eq!(g.data[0], 0);
        assert_eq!(g.data[3], 255);
        assert!(g.data[1] > 0 && g.data[1] < g.data[2]);
        // A flat bitmap stays as it is.
        let mut flat = GrayImage::new(3, 3, 200);
        flat.contrast_stretch();
        assert!(flat.data.iter().all(|&v| v == 200));
    }

    #[test]
    fn rotation_maps_back() {
        // A black pixel right of the centre moves below it when turned 90°
        // clockwise; the returned map leads back to where it was.
        let mut g = GrayImage::new(21, 11, 255);
        g.set(15, 5, 0);
        let (r, back) = g.rotated(90.0);
        assert_eq!((r.width, r.height), (11, 21));
        let (mut bx, mut by) = (0, 0);
        for y in 0..r.height {
            for x in 0..r.width {
                if r.get(x, y) < 128 {
                    (bx, by) = (x, y);
                }
            }
        }
        assert_eq!((bx, by), (5, 15));
        let p = back * Point::new(bx as f64 + 0.5, by as f64 + 0.5);
        assert!((p.x - 15.5).abs() < 1e-6 && (p.y - 5.5).abs() < 1e-6, "{p:?}");
        // A small angle grows the canvas a little.
        let (s, _) = g.rotated(3.0);
        assert!(s.width >= 21 && s.height > 11);
    }
}
