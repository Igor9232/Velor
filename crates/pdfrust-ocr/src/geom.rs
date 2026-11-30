//! Words and lines with their places. The same types hold pixel
//! coordinates (a [`Recognition`](crate::Recognition)) and page space
//! coordinates (an [`OcrPage`](crate::OcrPage)); both are y down.

use hayro_interpret::kurbo::{Affine, Point};

/// The corners of a word in reading orientation: top-left, top-right,
/// bottom-right, bottom-left. For text that is not rotated it is a
/// rectangle; deskewed text gives a turned one.
pub type Quad = [[f32; 2]; 4];

/// The quad of the rectangle `[x0, y0, x1, y1]`.
pub fn rect_quad(r: [f32; 4]) -> Quad {
    [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]]
}

/// The axis-aligned bounding box `[x0, y0, x1, y1]` of `q`.
pub fn quad_bbox(q: &Quad) -> [f32; 4] {
    let mut b = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for p in q {
        b[0] = b[0].min(p[0]);
        b[1] = b[1].min(p[1]);
        b[2] = b[2].max(p[0]);
        b[3] = b[3].max(p[1]);
    }
    b
}

/// `q` with every corner mapped through `t`.
pub(crate) fn map_quad(q: &Quad, t: Affine) -> Quad {
    q.map(|p| {
        let m = t * Point::new(p[0] as f64, p[1] as f64);
        [m.x as f32, m.y as f32]
    })
}

pub(crate) fn sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

pub(crate) fn add(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

pub(crate) fn scale(a: [f32; 2], s: f32) -> [f32; 2] {
    [a[0] * s, a[1] * s]
}

pub(crate) fn dot(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}

pub(crate) fn len(a: [f32; 2]) -> f32 {
    dot(a, a).sqrt()
}

pub(crate) fn lerp(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// One recognized word.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub quad: Quad,
}

impl Word {
    /// A word in the rectangle `[x0, y0, x1, y1]`.
    pub fn new(text: impl Into<String>, rect: [f32; 4]) -> Self {
        Self { text: text.into(), quad: rect_quad(rect) }
    }

    pub fn bbox(&self) -> [f32; 4] {
        quad_bbox(&self.quad)
    }

    /// Length of the baseline edge (bottom-left to bottom-right).
    pub fn width(&self) -> f32 {
        len(sub(self.quad[2], self.quad[3]))
    }

    /// Length of the left edge (bottom-left to top-left).
    pub fn height(&self) -> f32 {
        len(sub(self.quad[0], self.quad[3]))
    }

    pub fn center(&self) -> [f32; 2] {
        let b = self.bbox();
        [(b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5]
    }
}

/// One line of words, left to right.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Line {
    pub words: Vec<Word>,
}

impl Line {
    pub fn new(words: Vec<Word>) -> Self {
        Self { words }
    }

    /// Bounding box of all words (`[0; 4]` for an empty line).
    pub fn bbox(&self) -> [f32; 4] {
        let mut it = self.words.iter().map(Word::bbox);
        let Some(mut b) = it.next() else { return [0.0; 4] };
        for w in it {
            b = [b[0].min(w[0]), b[1].min(w[1]), b[2].max(w[2]), b[3].max(w[3])];
        }
        b
    }

    /// The words separated by single spaces.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for (i, w) in self.words.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(&w.text);
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quads_and_boxes() {
        let w = Word::new("abc", [10.0, 20.0, 40.0, 30.0]);
        assert_eq!(w.bbox(), [10.0, 20.0, 40.0, 30.0]);
        assert_eq!(w.width(), 30.0);
        assert_eq!(w.height(), 10.0);
        assert_eq!(w.center(), [25.0, 25.0]);
        let turned = map_quad(&w.quad, Affine::rotate(std::f64::consts::FRAC_PI_2));
        let b = quad_bbox(&turned);
        assert!((b[0] - -30.0).abs() < 1e-4 && (b[2] - -20.0).abs() < 1e-4, "{b:?}");
        assert!((b[1] - 10.0).abs() < 1e-4 && (b[3] - 40.0).abs() < 1e-4, "{b:?}");
        let line = Line::new(vec![w.clone(), Word::new("de", [45.0, 18.0, 60.0, 31.0])]);
        assert_eq!(line.text(), "abc de");
        assert_eq!(line.bbox(), [10.0, 18.0, 60.0, 31.0]);
        assert_eq!(Line::default().bbox(), [0.0; 4]);
    }
}
