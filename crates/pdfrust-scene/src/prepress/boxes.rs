//! The page boxes (MediaBox, CropBox, BleedBox, TrimBox, ArtBox) and
//! `/UserUnit` of a page, in page space.

use hayro_interpret::hayro_syntax::page::Page;
use pdfrust_core::kurbo::{Rect, Size};

/// One of the five page boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoxKind {
    Media,
    Crop,
    Bleed,
    Trim,
    Art,
}

impl BoxKind {
    pub const ALL: [BoxKind; 5] = [BoxKind::Media, BoxKind::Crop, BoxKind::Bleed, BoxKind::Trim, BoxKind::Art];

    /// The dictionary key.
    pub fn key(self) -> &'static [u8] {
        match self {
            BoxKind::Media => b"MediaBox",
            BoxKind::Crop => b"CropBox",
            BoxKind::Bleed => b"BleedBox",
            BoxKind::Trim => b"TrimBox",
            BoxKind::Art => b"ArtBox",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// A page box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageBox {
    pub kind: BoxKind,
    /// In PDF user space (y up), normalized, as the page dictionary gives it
    /// (or its default).
    pub pdf: Rect,
    /// In page space: points, origin at the top-left corner of the shown
    /// page (the crop box intersected with the media box, after `/Rotate`),
    /// y down. May extend outside `0..size`.
    pub rect: Rect,
    /// The page dictionary has this box (else it is the default: MediaBox
    /// for the CropBox, the CropBox for the others).
    pub explicit: bool,
}

impl PageBox {
    /// Size in millimetres as shown (after `/Rotate`). `rect` is in page
    /// space, which already includes `/UserUnit` (see `Document::page_size`);
    /// the argument is kept for compatibility and not applied again.
    pub fn size_mm(&self, _user_unit: f64) -> (f64, f64) {
        (pt_to_mm(self.rect.width()), pt_to_mm(self.rect.height()))
    }
}

/// The boxes of one page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageBoxes {
    /// Indexed by [`BoxKind::index`].
    pub boxes: [PageBox; 5],
    /// `/UserUnit` (default 1): the size of a user space unit in points.
    pub user_unit: f64,
    /// `/Rotate` in degrees.
    pub rotate: i32,
    /// The shown page in page space: `0, 0, width, height`.
    pub page: Size,
}

impl PageBoxes {
    pub fn get(&self, kind: BoxKind) -> &PageBox {
        &self.boxes[kind.index()]
    }

    /// Whether `b` reaches outside the shown page (and is only partly
    /// visible).
    pub fn outside_page(&self, b: &PageBox) -> bool {
        const EPS: f64 = 0.01;
        b.rect.x0 < -EPS || b.rect.y0 < -EPS || b.rect.x1 > self.page.width + EPS || b.rect.y1 > self.page.height + EPS
    }

    /// Final size and bleed, as a print shop reads them.
    pub fn geometry(&self) -> Geometry {
        let trim = self.get(BoxKind::Trim);
        let bleed = self.get(BoxKind::Bleed);
        // The bleed box is clipped to the media box (ISO 32000 14.11.2).
        let b = bleed.rect.intersect(self.get(BoxKind::Media).rect);
        let t = trim.rect;
        let mm = |pt: f64| pt_to_mm(pt.max(0.0));
        Geometry {
            trim_mm: trim.size_mm(self.user_unit),
            bleed_mm: [mm(t.x0 - b.x0), mm(t.y0 - b.y0), mm(b.x1 - t.x1), mm(b.y1 - t.y1)],
            trim_set: trim.explicit,
            bleed_set: bleed.explicit,
        }
    }
}

/// The final (trimmed) size of a page and the bleed round it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// TrimBox size in millimetres, as shown (after `/Rotate`).
    pub trim_mm: (f64, f64),
    /// Bleed beyond the TrimBox on each side, millimetres, as shown: left,
    /// top, right, bottom. Zero where the bleed box does not reach past it.
    pub bleed_mm: [f64; 4],
    /// The page dictionary has a TrimBox (else the CropBox is the final
    /// size).
    pub trim_set: bool,
    /// The page dictionary has a BleedBox (else the CropBox is the bleed).
    pub bleed_set: bool,
}

impl Geometry {
    /// Differences below this (millimetres) are rounding.
    pub const EPS_MM: f64 = 0.05;

    /// The smallest bleed of the four sides.
    pub fn min_bleed(&self) -> f64 {
        self.bleed_mm.iter().copied().fold(f64::INFINITY, f64::min)
    }

    /// The bleed when all four sides have the same.
    pub fn uniform_bleed(&self) -> Option<f64> {
        let (lo, hi) = self.bleed_mm.iter().fold((f64::INFINITY, 0.0f64), |(lo, hi), &b| (lo.min(b), hi.max(b)));
        (hi - lo <= Self::EPS_MM).then_some(lo)
    }

    /// No bleed at all on some side.
    pub fn lacks_bleed(&self) -> bool {
        self.min_bleed() < Self::EPS_MM
    }

    /// Same final size and bleed (to rounding).
    pub fn same_as(&self, o: &Geometry) -> bool {
        let near = |a: f64, b: f64| (a - b).abs() <= Self::EPS_MM;
        near(self.trim_mm.0, o.trim_mm.0)
            && near(self.trim_mm.1, o.trim_mm.1)
            && self.bleed_mm.iter().zip(o.bleed_mm.iter()).all(|(a, b)| near(*a, *b))
            && self.trim_set == o.trim_set
            && self.bleed_set == o.bleed_set
    }
}

pub fn pt_to_mm(pt: f64) -> f64 {
    pt * 25.4 / 72.0
}

fn normalized(r: Rect) -> Rect {
    Rect::new(r.x0.min(r.x1), r.y0.min(r.y1), r.x0.max(r.x1), r.y0.max(r.y1))
}

pub(crate) fn page_boxes(page: &Page<'_>, size: Size) -> PageBoxes {
    use hayro_interpret::hayro_syntax::object::Rect as PdfRect;
    let to_kurbo = |r: PdfRect| normalized(Rect::new(r.x0, r.y0, r.x1, r.y1));
    let dict = page.raw();
    let media = to_kurbo(page.media_box());
    let crop = to_kurbo(page.crop_box());
    // Page space, `/UserUnit` included (as the page size and the drawing).
    let t = crate::page_transform(page);
    let make = |kind: BoxKind, pdf: Rect, explicit: bool| PageBox { kind, pdf, rect: t.transform_rect_bbox(pdf), explicit };
    let own = |kind: BoxKind| dict.get::<PdfRect>(kind.key()).map(to_kurbo);
    let crop_explicit = dict.contains_key(BoxKind::Crop.key()) || crop != media;
    let boxes = [
        make(BoxKind::Media, media, true),
        make(BoxKind::Crop, crop, crop_explicit),
        own(BoxKind::Bleed).map_or(make(BoxKind::Bleed, crop, false), |r| make(BoxKind::Bleed, r, true)),
        own(BoxKind::Trim).map_or(make(BoxKind::Trim, crop, false), |r| make(BoxKind::Trim, r, true)),
        own(BoxKind::Art).map_or(make(BoxKind::Art, crop, false), |r| make(BoxKind::Art, r, true)),
    ];
    let user_unit = dict.get::<f32>(b"UserUnit").map(|u| u as f64).filter(|u| u.is_finite() && *u > 0.0).unwrap_or(1.0);
    use hayro_interpret::hayro_syntax::page::Rotation;
    let rotate = match page.rotation() {
        Rotation::None => 0,
        Rotation::Horizontal => 90,
        Rotation::Flipped => 180,
        Rotation::FlippedHorizontal => 270,
    };
    PageBoxes { boxes, user_unit, rotate, page: size }
}
