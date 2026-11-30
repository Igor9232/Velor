//! Where a page goes on the sheet: scaling, auto-rotation, centring, the
//! printer's printable area, `/UserUnit`, and the resolution it is
//! rasterized at.
//!
//! Device coordinates are the printer's pixels with the origin at the corner
//! of the printable area, as a printer DC draws (`HORZRES` x `VERTRES`); the
//! sheet extends `offset` beyond it to the top and left.
//!
//! [`place`] puts one page on a whole sheet; [`place_frame`] puts a page (or
//! a part of one) into any rectangle of the sheet, turned by quarter turns,
//! which is what the imposition (`impose.rs`: n-up, booklets, posters)
//! builds on.

use pdfrust_core::kurbo::{Affine, Rect, Size};

/// Standard quality rasterizes at most at this resolution; GDI stretches
/// the bands to the printer's resolution (smoothly, `HALFTONE`).
pub const MAX_RASTER_DPI: f64 = 600.0;
/// High quality rasterizes at the printer's own resolution up to this, so
/// nothing is stretched (bands bound the memory).
pub const MAX_HIGH_DPI: f64 = 1200.0;
/// Cap on the raster pixels of one page (a plotter sheet at 600 dpi would
/// be ~0.5 Gpx); beyond it the raster resolution drops.
pub const MAX_RASTER_PIXELS: f64 = 100e6;
/// The same for high quality: Letter and A4 at 1200 dpi (~140 Mpx) fit.
pub const MAX_HIGH_PIXELS: f64 = 160e6;

/// A printer's sheet as its device context reports it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paper {
    /// Device pixels per inch (`LOGPIXELSX/Y`).
    pub dpi: (f64, f64),
    /// The whole sheet in device pixels (`PHYSICALWIDTH/HEIGHT`).
    pub size: (i32, i32),
    /// Top-left corner of the printable area on the sheet (`PHYSICALOFFSETX/Y`).
    pub offset: (i32, i32),
    /// The printable area (`HORZRES`, `VERTRES`).
    pub printable: (i32, i32),
}

impl Paper {
    /// A simulated printer: a sheet of `w_mm x h_mm` at `dpi` with the same
    /// unprintable margin on every side.
    pub fn simulated(w_mm: f64, h_mm: f64, dpi: f64, margin_mm: f64) -> Self {
        let px = |mm: f64| (mm / 25.4 * dpi).round() as i32;
        let (w, h, m) = (px(w_mm), px(h_mm), px(margin_mm));
        Paper { dpi: (dpi, dpi), size: (w, h), offset: (m, m), printable: ((w - 2 * m).max(1), (h - 2 * m).max(1)) }
    }

    /// The same sheet at another resolution (print previews).
    pub fn at_dpi(&self, dpi: f64) -> Self {
        let (kx, ky) = (dpi / self.dpi.0.max(1.0), dpi / self.dpi.1.max(1.0));
        let x = |v: i32| (v as f64 * kx).round() as i32;
        let y = |v: i32| (v as f64 * ky).round() as i32;
        Paper {
            dpi: (dpi, dpi),
            size: (x(self.size.0).max(1), y(self.size.1).max(1)),
            offset: (x(self.offset.0), y(self.offset.1)),
            printable: (x(self.printable.0).max(1), y(self.printable.1).max(1)),
        }
    }

    /// Sheet sizes by name, millimetres (portrait).
    pub fn named(name: &str) -> Option<(f64, f64)> {
        Some(match name.to_ascii_lowercase().as_str() {
            "a5" => (148.0, 210.0),
            "a4" => (210.0, 297.0),
            "a3" => (297.0, 420.0),
            "a0" => (841.0, 1189.0),
            "letter" => (215.9, 279.4),
            "legal" => (215.9, 355.6),
            _ => return None,
        })
    }

    /// The printable area in inches.
    pub fn printable_in(&self) -> (f64, f64) {
        (self.printable.0.max(1) as f64 / self.dpi.0.max(1.0), self.printable.1.max(1) as f64 / self.dpi.1.max(1.0))
    }

    pub fn landscape(&self) -> bool {
        self.size.0 > self.size.1
    }
}

/// How pages are sized on the sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scaling {
    /// As large as fits the printable area (smaller and larger pages).
    #[default]
    Fit,
    /// At their real size, cut off where they do not fit.
    Actual,
    /// Real size, but pages too large for the printable area are made to fit.
    Shrink,
    /// This percentage of the real size (cut off where it does not fit).
    Custom(u16),
}

/// Raster resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    /// At most 600 dpi, smoothly stretched to the printer's resolution.
    #[default]
    Standard,
    /// The printer's resolution up to 1200 dpi: nothing is stretched (four
    /// times the data of 600 dpi for a 1200 dpi printer).
    High,
}

impl Quality {
    pub fn limits(self) -> (f64, f64) {
        match self {
            Quality::Standard => (MAX_RASTER_DPI, MAX_RASTER_PIXELS),
            Quality::High => (MAX_HIGH_DPI, MAX_HIGH_PIXELS),
        }
    }
}

/// What is sent to the printer (`vector.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Output {
    /// Every sheet as an image (the raster path; most compatible).
    #[default]
    Image,
    /// Shapes, text outlines, clips and images as GDI drawing commands
    /// where that is exact, with a searchable text layer; what needs
    /// compositing as images (`vector.rs`).
    Automatic,
}

/// Which pages of the chosen range are printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageSet {
    #[default]
    All,
    /// Pages 1, 3, 5 ... (page numbers, not positions in the range).
    Odd,
    Even,
}

/// What of the page's annotations is printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnnotMode {
    /// The page and its form fields, without comments.
    Document,
    /// The page with every annotation that has the Print flag.
    #[default]
    DocumentAndMarkups,
    /// Only the filled-in form fields (on pre-printed forms).
    FormFieldsOnly,
}

/// Order of the pages of an n-up sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Order {
    /// Left to right, then down.
    #[default]
    Horizontal,
    /// Right to left, then down.
    HorizontalReversed,
    /// Top to bottom, then right.
    Vertical,
    /// Top to bottom, then left.
    VerticalReversed,
}

/// Which sides of a booklet are printed (printers without duplex: print
/// the fronts, turn the stack over, print the backs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sides {
    #[default]
    Both,
    Front,
    Back,
}

/// How pages are laid out on sheets.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Layout {
    /// One page per sheet, sized by [`Options::scaling`].
    #[default]
    Single,
    /// Several pages per sheet (2, 4, 6, 9 or 16), each fitted to its cell.
    NUp { per_sheet: u8, order: Order, borders: bool },
    /// Folded booklet: two pages per side, both sides, in booklet order.
    Booklet { sides: Sides },
    /// A large page over several sheets: `scale` percent of its real size,
    /// neighbouring tiles overlapping by `overlap_mm`.
    Poster { scale: u16, overlap_mm: f64, marks: bool },
}

pub const NUP_CHOICES: [u8; 5] = [2, 4, 6, 9, 16];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub scaling: Scaling,
    /// Turn a landscape page on portrait paper (and the other way round).
    pub auto_rotate: bool,
    /// Centre the page on the sheet (else: top-left of the printable area).
    pub centre: bool,
    pub layout: Layout,
    pub page_set: PageSet,
    pub reverse: bool,
    /// Print the visible part of the current page only.
    pub current_view: bool,
    pub grayscale: bool,
    /// Black of the page's own black ink (`0 0 0 1 k`, `0 g`) prints as
    /// RGB 0,0,0 (black toner only), not as the 4-colour mix its CMYK to
    /// RGB conversion gives.
    pub pure_black: bool,
    pub annots: AnnotMode,
    pub quality: Quality,
    pub output: Output,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            scaling: Scaling::Fit,
            auto_rotate: true,
            centre: true,
            layout: Layout::Single,
            page_set: PageSet::All,
            reverse: false,
            current_view: false,
            grayscale: false,
            pure_black: true,
            annots: AnnotMode::DocumentAndMarkups,
            quality: Quality::Standard,
            output: Output::Image,
        }
    }
}

/// An integer rectangle of device or raster pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl IRect {
    pub fn w(&self) -> i32 {
        self.x1 - self.x0
    }
    pub fn h(&self) -> i32 {
        self.y1 - self.y0
    }
    pub fn intersect(&self, o: &IRect) -> IRect {
        IRect { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) }
    }
}

/// One page placed on a sheet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// Turned a quarter counter-clockwise (its top towards the left edge),
    /// or three quarters (`quarter` odd).
    pub rotated: bool,
    /// Quarter turns counter-clockwise (0..=3).
    pub quarter: u8,
    /// 1 = real size.
    pub scale: f64,
    /// The whole page in device pixels (may reach past the printable area).
    pub page: IRect,
    /// Its part inside the printable area (and its cell): what is
    /// rasterized and sent.
    pub dest: IRect,
    /// Raster size for `dest`, pixels.
    pub raster: (u32, u32),
    /// Page space (the display list's units, y down) to raster pixels.
    pub page_to_raster: Affine,
}

impl Placement {
    /// Device rows that raster rows `r0..r1` cover. Consecutive bands get
    /// adjoining device rows: no gaps, no overlaps.
    pub fn dest_rows(&self, r0: u32, r1: u32) -> (i32, i32) {
        let map = |r: u32| self.dest.y0 + scale_round(r, self.dest.h(), self.raster.1);
        (map(r0), map(r1))
    }

    /// Whether the raster is sent at the device's own resolution (no
    /// stretching).
    pub fn one_to_one(&self) -> bool {
        self.raster == (self.dest.w() as u32, self.dest.h() as u32)
    }
}

/// `r * num / den`, rounded.
pub(super) fn scale_round(r: u32, num: i32, den: u32) -> i32 {
    ((r as i64 * num as i64 * 2 + den as i64) / (2 * den as i64)) as i32
}

/// What of a page is placed: `src` (page space) at `unit` points per page
/// space unit (`/UserUnit`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Source {
    pub src: Rect,
    pub unit: f64,
}

impl Source {
    /// A whole page of `size` page-space units.
    pub fn page(size: Size, unit: f64) -> Self {
        Source { src: Rect::new(0.0, 0.0, size.width, size.height), unit: sane_unit(unit) }
    }

    /// Size in points.
    pub fn size_pt(&self) -> (f64, f64) {
        ((self.src.width() * self.unit).max(1e-3), (self.src.height() * self.unit).max(1e-3))
    }

    /// Size in points after `quarter` quarter turns.
    pub fn turned_pt(&self, quarter: u8) -> (f64, f64) {
        let (w, h) = self.size_pt();
        if quarter % 2 == 1 {
            (h, w)
        } else {
            (w, h)
        }
    }
}

pub fn sane_unit(u: f64) -> f64 {
    if u.is_finite() && u > 0.0 {
        u.clamp(1e-3, 75_000.0)
    } else {
        1.0
    }
}

/// Place a page of `page_pt` page-space units at `/UserUnit` `unit` (as the
/// document has it, after its own `/Rotate`; the viewer's view rotation is a
/// viewing aid and is not applied) on `paper`. `None` when nothing of it
/// lands in the printable area.
#[allow(dead_code)]
pub fn place(page_pt: Size, paper: &Paper, opts: &Options) -> Option<Placement> {
    let (d, p) = opts.quality.limits();
    place_with(page_pt, paper, opts, d, p)
}

pub fn place_with(page_pt: Size, paper: &Paper, opts: &Options, max_dpi: f64, max_pixels: f64) -> Option<Placement> {
    place_source(&Source::page(page_pt, 1.0), paper, opts, max_dpi, max_pixels)
}

/// [`place`] for any [`Source`] (user units, the current view).
pub fn place_source(s: &Source, paper: &Paper, opts: &Options, max_dpi: f64, max_pixels: f64) -> Option<Placement> {
    let (w_pt, h_pt) = s.size_pt();
    let (dx, dy) = (paper.dpi.0.max(1.0), paper.dpi.1.max(1.0));
    let (aw, ah) = (paper.printable.0.max(1), paper.printable.1.max(1));
    let (aw_in, ah_in) = paper.printable_in();
    let rotated = opts.auto_rotate && w_pt != h_pt && (w_pt > h_pt) != (aw_in > ah_in);
    let quarter = rotated as u8;
    let (pw, ph) = s.turned_pt(quarter);
    let fit = (aw_in / (pw / 72.0)).min(ah_in / (ph / 72.0));
    let scale = match opts.scaling {
        Scaling::Fit => fit,
        Scaling::Actual => 1.0,
        Scaling::Shrink => fit.min(1.0),
        Scaling::Custom(pct) => pct.clamp(1, 10_000) as f64 / 100.0,
    };
    // Page edges on whole device pixels.
    let dw = ((pw / 72.0 * scale * dx).round() as i32).max(1);
    let dh = ((ph / 72.0 * scale * dy).round() as i32).max(1);
    let pos = |sheet: i32, offset: i32, area: i32, size: i32| {
        let p = if opts.centre { ((sheet - size) as f64 / 2.0 - offset as f64).round() as i32 } else { 0 };
        // Inside the printable area if it fits there, else covering it.
        if size <= area {
            p.clamp(0, area - size)
        } else {
            p.clamp(area - size, 0)
        }
    };
    let x = pos(paper.size.0, paper.offset.0, aw, dw);
    let y = pos(paper.size.1, paper.offset.1, ah, dh);
    let page = IRect { x0: x, y0: y, x1: x + dw, y1: y + dh };
    let clip = IRect { x0: 0, y0: 0, x1: aw, y1: ah };
    finish(s, quarter, scale, page, clip, paper, max_dpi, max_pixels)
}

/// Place `s` turned `quarter` quarter turns counter-clockwise so that it
/// covers `frame` (inches from the printable area's corner; its aspect
/// should be the turned page's), visible only inside `clip` (inches, cut to
/// the printable area). `None` when nothing of it is visible.
pub fn place_frame(s: &Source, quarter: u8, frame: Rect, clip: Rect, paper: &Paper, max_dpi: f64, max_pixels: f64) -> Option<Placement> {
    let (dx, dy) = (paper.dpi.0.max(1.0), paper.dpi.1.max(1.0));
    let (pw, _) = s.turned_pt(quarter);
    let x0 = (frame.x0 * dx).round() as i32;
    let y0 = (frame.y0 * dy).round() as i32;
    let page = IRect { x0, y0, x1: x0 + ((frame.width() * dx).round() as i32).max(1), y1: y0 + ((frame.height() * dy).round() as i32).max(1) };
    let printable = IRect { x0: 0, y0: 0, x1: paper.printable.0.max(1), y1: paper.printable.1.max(1) };
    let c = IRect { x0: (clip.x0 * dx).round() as i32, y0: (clip.y0 * dy).round() as i32, x1: (clip.x1 * dx).round() as i32, y1: (clip.y1 * dy).round() as i32 };
    let scale = frame.width() * 72.0 / pw;
    finish(s, quarter % 4, scale, page, c.intersect(&printable), paper, max_dpi, max_pixels)
}

/// `quarter` quarter turns counter-clockwise of a `w x h` box (y down): the
/// top edge goes to the left, the turned box starts at the origin.
pub fn turn(quarter: u8, w: f64, h: f64) -> Affine {
    match quarter % 4 {
        0 => Affine::IDENTITY,
        1 => Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, w]),
        2 => Affine::new([-1.0, 0.0, 0.0, -1.0, w, h]),
        _ => Affine::new([0.0, 1.0, -1.0, 0.0, h, 0.0]),
    }
}

#[allow(clippy::too_many_arguments)]
fn finish(s: &Source, quarter: u8, scale: f64, page: IRect, clip: IRect, paper: &Paper, max_dpi: f64, max_pixels: f64) -> Option<Placement> {
    let (dx, dy) = (paper.dpi.0.max(1.0), paper.dpi.1.max(1.0));
    let dest = page.intersect(&clip);
    if dest.w() <= 0 || dest.h() <= 0 {
        return None;
    }
    let (mut kx, mut ky) = ((max_dpi / dx).min(1.0), (max_dpi / dy).min(1.0));
    let px = dest.w() as f64 * kx * dest.h() as f64 * ky;
    if px > max_pixels {
        let f = (max_pixels / px).sqrt();
        kx *= f;
        ky *= f;
    }
    let raster = (((dest.w() as f64 * kx).round() as u32).max(1), ((dest.h() as f64 * ky).round() as u32).max(1));
    let (w_pt, h_pt) = s.size_pt();
    let (pw, ph) = s.turned_pt(quarter);
    // Page space -> points (user unit, from the source's corner) -> turned
    // points -> device pixels -> raster pixels.
    let to_pt = Affine::scale(s.unit) * Affine::translate((-s.src.x0, -s.src.y0));
    let to_device = Affine::translate((page.x0 as f64, page.y0 as f64)) * Affine::scale_non_uniform(page.w() as f64 / pw, page.h() as f64 / ph) * turn(quarter, w_pt, h_pt);
    let to_raster = Affine::scale_non_uniform(raster.0 as f64 / dest.w() as f64, raster.1 as f64 / dest.h() as f64)
        * Affine::translate((-(dest.x0 as f64), -(dest.y0 as f64)));
    Some(Placement { rotated: quarter % 2 == 1, quarter, scale, page, dest, raster, page_to_raster: to_raster * to_device * to_pt })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfrust_core::kurbo::Point;

    const A4_PT: Size = Size::new(595.0, 842.0);
    const LETTER_LANDSCAPE_PT: Size = Size::new(792.0, 612.0);

    fn a4(dpi: f64) -> Paper {
        Paper::simulated(210.0, 297.0, dpi, 5.0)
    }

    #[test]
    fn fit_fills_the_printable_area() {
        let paper = a4(300.0);
        let p = place(A4_PT, &paper, &Options::default()).unwrap();
        assert!(!p.rotated);
        // As wide or as tall as the printable area, and inside it.
        assert!(p.page.w() == paper.printable.0 || p.page.h() == paper.printable.1);
        assert!(p.page.w() <= paper.printable.0 && p.page.h() <= paper.printable.1);
        // Centred on the sheet (same margins all round): equal left/right.
        let left = p.page.x0 + paper.offset.0;
        let right = paper.size.0 - (p.page.x1 + paper.offset.0);
        assert!((left - right).abs() <= 1, "{left} vs {right}");
        assert_eq!(p.dest, p.page);
        assert_eq!(p.raster, (p.dest.w() as u32, p.dest.h() as u32), "300 dpi is rasterized 1:1");
        assert!(p.one_to_one());
        // The page corners land on the page rectangle.
        let c = p.page_to_raster * Point::new(A4_PT.width, A4_PT.height);
        assert!((c.x - p.raster.0 as f64).abs() < 1e-6 && (c.y - p.raster.1 as f64).abs() < 1e-6);
    }

    #[test]
    fn landscape_pages_turn_on_portrait_paper() {
        let paper = a4(300.0);
        let p = place(LETTER_LANDSCAPE_PT, &paper, &Options::default()).unwrap();
        assert!(p.rotated);
        assert!(p.page.h() > p.page.w(), "the turned page is portrait");
        // The page's top-left corner goes to the bottom-left of its box.
        let tl = p.page_to_raster * Point::ZERO;
        assert!(tl.x.abs() < 1e-6 && (tl.y - p.raster.1 as f64).abs() < 1e-6, "{tl:?}");
        let off = place(LETTER_LANDSCAPE_PT, &paper, &Options { auto_rotate: false, ..Default::default() }).unwrap();
        assert!(!off.rotated);
        assert!(off.page.w() > off.page.h());
        assert_eq!(off.page.w(), paper.printable.0, "width-limited without turning");
        // Landscape paper: a landscape page needs no turn, a portrait one does.
        let land = Paper { size: (paper.size.1, paper.size.0), printable: (paper.printable.1, paper.printable.0), ..paper };
        assert!(!place(LETTER_LANDSCAPE_PT, &land, &Options::default()).unwrap().rotated);
        assert!(place(A4_PT, &land, &Options::default()).unwrap().rotated);
    }

    #[test]
    fn actual_size_and_shrink() {
        let paper = a4(600.0);
        let actual = Options { scaling: Scaling::Actual, centre: false, ..Default::default() };
        // A 3 x 2 inch page at real size: 1800 x 1200 device pixels.
        let small = Size::new(216.0, 144.0);
        let p = place(small, &paper, &Options { auto_rotate: false, ..actual }).unwrap();
        assert_eq!((p.page.w(), p.page.h()), (1800, 1200));
        assert_eq!((p.page.x0, p.page.y0), (0, 0), "not centred: top-left of the printable area");
        assert_eq!(p.scale, 1.0);
        // Shrink leaves a small page alone and fits a big one.
        let shrink = Options { scaling: Scaling::Shrink, ..Default::default() };
        assert_eq!(place(small, &paper, &shrink).unwrap().scale, 1.0);
        let a3 = Size::new(842.0, 1191.0);
        let s = place(a3, &paper, &shrink).unwrap();
        assert!(s.scale < 1.0 && (s.page.w() == paper.printable.0 || s.page.h() == paper.printable.1));
        // At real size an A3 page is cut to the printable area.
        let cut = place(a3, &paper, &actual).unwrap();
        assert_eq!(cut.dest, IRect { x0: 0, y0: 0, x1: paper.printable.0, y1: paper.printable.1 });
        assert!(cut.page.w() > cut.dest.w() && cut.page.h() > cut.dest.h());
        // Centred, the cut is shared by both sides.
        let centred = place(a3, &paper, &Options { centre: true, ..actual }).unwrap();
        assert!(centred.page.x0 < 0 && centred.page.x1 > paper.printable.0);
    }

    #[test]
    fn custom_scale_and_user_unit() {
        let paper = a4(600.0);
        let o = Options { scaling: Scaling::Custom(50), auto_rotate: false, centre: false, ..Default::default() };
        let p = place(Size::new(216.0, 144.0), &paper, &o).unwrap();
        assert_eq!((p.page.w(), p.page.h()), (900, 600));
        assert_eq!(p.scale, 0.5);
        // /UserUnit 2: a 108 x 72 unit page is 3 x 2 inches.
        let (d, px) = Quality::Standard.limits();
        let o = Options { scaling: Scaling::Actual, ..o };
        let p = place_source(&Source::page(Size::new(108.0, 72.0), 2.0), &paper, &o, d, px).unwrap();
        assert_eq!((p.page.w(), p.page.h()), (1800, 1200));
        let c = p.page_to_raster * Point::new(108.0, 72.0);
        assert!((c.x - 1800.0).abs() < 1e-6 && (c.y - 1200.0).abs() < 1e-6, "{c:?}");
        // Insane units fall back to 1.
        assert_eq!(Source::page(Size::new(1.0, 1.0), f64::NAN).unit, 1.0);
        assert_eq!(Source::page(Size::new(1.0, 1.0), -3.0).unit, 1.0);
    }

    #[test]
    fn raster_resolution_is_capped() {
        // 1200 dpi printer: rasterized at 600 dpi, sent stretched 2x.
        let paper = a4(1200.0);
        let p = place(A4_PT, &paper, &Options::default()).unwrap();
        assert_eq!(p.raster.0, (p.dest.w() as f64 / 2.0).round() as u32);
        assert_eq!(p.raster.1, (p.dest.h() as f64 / 2.0).round() as u32);
        assert!(!p.one_to_one());
        // High quality: 1:1 at 1200 dpi, nothing stretched.
        let hq = place(A4_PT, &paper, &Options { quality: Quality::High, ..Default::default() }).unwrap();
        assert!(hq.one_to_one(), "{:?} vs {:?}", hq.raster, hq.dest);
        // A0 at 600 dpi (~540 Mpx) is capped at ~100 Mpx.
        let a0 = Paper::simulated(841.0, 1189.0, 600.0, 5.0);
        let big = place(Size::new(2384.0, 3370.0), &a0, &Options::default()).unwrap();
        let px = big.raster.0 as f64 * big.raster.1 as f64;
        assert!(px <= MAX_RASTER_PIXELS * 1.001 && px > MAX_RASTER_PIXELS * 0.99, "{px}");
        // Bands map to adjoining device rows covering the whole page.
        let mut y = big.dest.y0;
        for r in (0..big.raster.1).step_by(333) {
            let (a, b) = big.dest_rows(r, (r + 333).min(big.raster.1));
            assert_eq!(a, y);
            y = b;
        }
        assert_eq!(y, big.dest.y1);
    }

    #[test]
    fn asymmetric_margins_keep_the_page_printable() {
        // Wide left margin: centring on the sheet would push a fitted page
        // out on the right; it stays inside the printable area.
        let paper = Paper { dpi: (300.0, 300.0), size: (2480, 3508), offset: (300, 50), printable: (2080, 3408) };
        let p = place(Size::new(500.0, 500.0), &paper, &Options::default()).unwrap();
        assert!(p.page.x0 >= 0 && p.page.x1 <= paper.printable.0);
        assert_eq!(p.dest, p.page);
    }

    #[test]
    fn quarter_turns_map_corners() {
        // A 200 x 100 box: where its top-left corner and its top-right
        // corner go for each turn.
        let (w, h) = (200.0, 100.0);
        let cases = [
            (0, Point::new(0.0, 0.0), Point::new(200.0, 0.0)),
            // Counter-clockwise: the top edge is the left edge, upwards.
            (1, Point::new(0.0, 200.0), Point::new(0.0, 0.0)),
            (2, Point::new(200.0, 100.0), Point::new(0.0, 100.0)),
            (3, Point::new(100.0, 0.0), Point::new(100.0, 200.0)),
        ];
        for (q, tl, tr) in cases {
            let t = turn(q, w, h);
            assert!((t * Point::ZERO - tl).hypot() < 1e-9, "q{q}: {:?}", t * Point::ZERO);
            assert!((t * Point::new(w, 0.0) - tr).hypot() < 1e-9, "q{q}: {:?}", t * Point::new(w, 0.0));
        }
    }

    #[test]
    fn frames_place_part_of_a_page() {
        let paper = a4(100.0);
        // The right half of a 200 x 100 pt page into a 1 x 1 inch frame
        // (100 pt -> 72 pt: scale 0.72), at 1, 1 inch.
        let s = Source { src: Rect::new(100.0, 0.0, 200.0, 100.0), unit: 1.0 };
        let p = place_frame(&s, 0, Rect::new(1.0, 1.0, 2.0, 2.0), Rect::new(0.0, 0.0, 100.0, 100.0), &paper, 600.0, 1e9).unwrap();
        assert_eq!(p.page, IRect { x0: 100, y0: 100, x1: 200, y1: 200 });
        assert!((p.scale - 0.72).abs() < 1e-9);
        let a = p.page_to_raster * Point::new(100.0, 0.0);
        assert!(a.x.abs() < 1e-9 && a.y.abs() < 1e-9, "{a:?}");
        // A clip cuts it.
        let p = place_frame(&s, 0, Rect::new(1.0, 1.0, 2.0, 2.0), Rect::new(0.0, 0.0, 1.5, 100.0), &paper, 600.0, 1e9).unwrap();
        assert_eq!(p.dest, IRect { x0: 100, y0: 100, x1: 150, y1: 200 });
        // Entirely clipped: nothing.
        assert!(place_frame(&s, 0, Rect::new(1.0, 1.0, 2.0, 2.0), Rect::new(3.0, 3.0, 4.0, 4.0), &paper, 600.0, 1e9).is_none());
    }
}
