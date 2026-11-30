//! The page pipeline: does a page need OCR, render it, recognize, map the
//! words to page space.

use std::panic::{catch_unwind, AssertUnwindSafe};

use hayro_interpret::font::GlyphRun;
use hayro_interpret::kurbo::{Affine, BezPath, Rect};
use hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache,
    InterpreterSettings, SoftMask, TransformExt,
};
use pdfrust_scene::Document;

use crate::engine::{score_text, CancelToken, Engine, LanguageChoice};
use crate::error::{OcrError, Result};
use crate::geom::{map_quad, Line};
use crate::image::GrayImage;
use crate::layer::OcrPage;
use crate::layout::unify_line_heights;

/// When a page counts as a scan that needs OCR (see [`PageAnalysis::needs_ocr`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Heuristic {
    /// At most this many extractable characters (white space not counted):
    /// a scanner's stamp or page number does not make a page "text".
    pub max_text_chars: usize,
    /// At least this fraction of the page covered by images of a real
    /// resolution (not a stretched pixel used as a background colour).
    pub min_image_coverage: f32,
    /// Images below this resolution (pixels per inch as placed) are not
    /// counted as scans.
    pub min_image_dpi: f32,
}

impl Default for Heuristic {
    fn default() -> Self {
        Self { max_text_chars: 32, min_image_coverage: 0.25, min_image_dpi: 50.0 }
    }
}

/// Which pages [`ocr_document`] recognizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrPolicy {
    /// Pages that [`PageAnalysis::needs_ocr`].
    #[default]
    Auto,
    /// Every page, also pages with text (forced).
    Always,
    /// None (analysis only).
    Never,
}

impl OcrPolicy {
    pub fn decide(self, analysis: &PageAnalysis, heuristic: &Heuristic) -> bool {
        match self {
            OcrPolicy::Auto => analysis.needs_ocr(heuristic),
            OcrPolicy::Always => true,
            OcrPolicy::Never => false,
        }
    }
}

/// What a page holds, for the OCR decision.
#[derive(Debug, Clone, PartialEq)]
pub struct PageAnalysis {
    /// Extractable characters (`pdfrust_scene`'s page text, white space not
    /// counted; an OCR layer's text included).
    pub text_chars: usize,
    /// Fraction of the page covered by images of at least
    /// [`Heuristic::min_image_dpi`] (0..1; overlapping images count once).
    pub image_coverage: f32,
    /// The page already has a text layer written by this crate.
    pub has_ocr_layer: bool,
}

impl PageAnalysis {
    /// No (or negligible) text, much of the page covered by images, and no
    /// OCR layer of ours yet.
    pub fn needs_ocr(&self, h: &Heuristic) -> bool {
        !self.has_ocr_layer && self.text_chars <= h.max_text_chars && self.image_coverage >= h.min_image_coverage
    }
}

/// Cells per side of the coverage grid.
const GRID: usize = 64;

/// Marks the grid cells (of the page) whose centres images cover.
struct CoverageDevice {
    page: Rect,
    cells: Vec<bool>,
    min_dpi: f64,
}

impl<'a> Device<'a> for CoverageDevice {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let (w, h) = (image.width() as f64, image.height() as f64);
        if !(w > 0.0 && h > 0.0) {
            return;
        }
        let b = props.transform.transform_rect_bbox(Rect::new(0.0, 0.0, w, h));
        if !(b.width() > 0.0 && b.height() > 0.0) {
            return;
        }
        // Resolution as placed: pixels across the shorter side per inch.
        let dpi = (w.min(h) / b.width().min(b.height()).max(1e-6)) * 72.0;
        if dpi < self.min_dpi {
            return;
        }
        let (pw, ph) = (self.page.width(), self.page.height());
        for gy in 0..GRID {
            let cy = (gy as f64 + 0.5) / GRID as f64 * ph;
            if cy < b.y0 || cy > b.y1 {
                continue;
            }
            for gx in 0..GRID {
                let cx = (gx as f64 + 0.5) / GRID as f64 * pw;
                if cx >= b.x0 && cx <= b.x1 {
                    self.cells[gy * GRID + gx] = true;
                }
            }
        }
    }
}

/// Page `index`'s transform from user space to page space and its size.
fn page_geometry(page: &hayro_interpret::hayro_syntax::page::Page<'_>) -> (Affine, Rect) {
    let uu = page.user_unit() as f64;
    let uu = if uu.is_finite() && uu > 0.0 { uu } else { 1.0 };
    let (w, h) = page.render_dimensions();
    (Affine::scale(uu) * page.initial_transform(true).to_kurbo(), Rect::new(0.0, 0.0, w as f64 * uu, h as f64 * uu))
}

/// The fraction of page `index` that images of at least `min_dpi` cover
/// (on a 64 x 64 grid). Interprets the page without decoding any image.
pub fn image_coverage(doc: &Document, index: usize, min_dpi: f32) -> Result<f32> {
    let pages = doc.pdf().pages();
    let page = pages.get(index).ok_or(OcrError::Page { page: index, reason: "out of range".into() })?;
    let (transform, rect) = page_geometry(page);
    catch_unwind(AssertUnwindSafe(|| {
        let cache = InterpreterCache::new();
        let mut ctx = Context::new(transform, rect, &cache, page.xref(), InterpreterSettings::default());
        let mut dev = CoverageDevice { page: rect, cells: vec![false; GRID * GRID], min_dpi: min_dpi as f64 };
        interpret_page(page, &mut ctx, &mut dev);
        dev.cells.iter().filter(|c| **c).count() as f32 / (GRID * GRID) as f32
    }))
    .map_err(|_| OcrError::Page { page: index, reason: "interpreter panicked".into() })
}

/// Look at page `index`: its extractable text and image coverage.
pub fn analyze_page(doc: &Document, index: usize, heuristic: &Heuristic) -> Result<PageAnalysis> {
    let text = doc.page_text(index).map_err(|e| OcrError::Page { page: index, reason: e.to_string() })?;
    let text_chars = text.chars().iter().filter(|c| !c.is_whitespace()).count();
    let image_coverage = image_coverage(doc, index, heuristic.min_image_dpi)?;
    let has_ocr_layer = crate::pdf::has_text_layer(doc, index);
    Ok(PageAnalysis { text_chars, image_coverage, has_ocr_layer })
}

/// Preparation of the bitmap before recognition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preprocess {
    /// Stretch the grey levels (faint scans).
    pub contrast: bool,
    /// Turn the bitmap by the angle the engine reports and recognize once
    /// more; the second result is kept when it scores at least as well.
    /// Off by default: the Windows engine deskews internally already (its
    /// word boxes are mapped back to turned quads either way, see
    /// `engine_frame`), so the second pass mostly doubles the time; it can
    /// help on strongly tilted scans.
    pub deskew: bool,
    /// Angles (degrees) from which on deskewing is tried, and up to which.
    pub min_skew: f64,
    pub max_skew: f64,
}

impl Default for Preprocess {
    fn default() -> Self {
        Self { contrast: true, deskew: false, min_skew: 0.4, max_skew: 20.0 }
    }
}

/// How pages are recognized.
#[derive(Debug, Clone, PartialEq)]
pub struct PageOptions {
    /// Rendering resolution (default 300), reduced for huge pages.
    pub dpi: f32,
    /// Largest bitmap rendered for a page (pixels; default 64 Mpx).
    pub max_pixels: u64,
    pub language: LanguageChoice,
    pub preprocess: Preprocess,
    /// Which pages [`ocr_document`] recognizes.
    pub policy: OcrPolicy,
    pub heuristic: Heuristic,
}

impl Default for PageOptions {
    fn default() -> Self {
        Self {
            dpi: 300.0,
            max_pixels: 64 << 20,
            language: LanguageChoice::UserProfile,
            preprocess: Preprocess::default(),
            policy: OcrPolicy::Auto,
            heuristic: Heuristic::default(),
        }
    }
}

/// A page rendered for recognition.
#[derive(Debug, Clone)]
pub struct Rendered {
    pub image: GrayImage,
    /// The resolution it was rendered at (pixels per inch of the page as
    /// shown; `/UserUnit` applied).
    pub dpi: f32,
    /// The page size in page space (points).
    pub size: [f32; 2],
}

/// `dpi`, reduced so that a page of `size` points has at most `max_pixels`
/// pixels and at most 32 767 on a side (36..=1200).
pub fn effective_dpi(size: [f32; 2], dpi: f32, max_pixels: u64) -> f32 {
    let mut dpi = if dpi.is_finite() { dpi.clamp(36.0, 1200.0) } else { 300.0 };
    let (w, h) = (size[0].max(1.0) as f64, size[1].max(1.0) as f64);
    let px = w * h * (dpi as f64 / 72.0).powi(2);
    if px > max_pixels.max(1) as f64 {
        dpi = (dpi as f64 * (max_pixels as f64 / px).sqrt()) as f32;
    }
    let side = 32_767.0 * 72.0 / w.max(h);
    dpi.min(side as f32).max(1.0)
}

/// The map from the pixels of a page rendered at `dpi` to page space.
pub fn pixel_to_page(dpi: f32) -> Affine {
    Affine::scale(72.0 / dpi as f64)
}

/// Render page `index` in grey on white on the CPU (hayro), at `dpi` or
/// less (see [`effective_dpi`]). The bitmap is the page as shown: rotated
/// by `/Rotate`, cropped to the crop box.
pub fn render_page(doc: &Document, index: usize, dpi: f32, max_pixels: u64) -> Result<Rendered> {
    let pages = doc.raw_pdf().pages();
    let page = pages.get(index).ok_or(OcrError::Page { page: index, reason: "out of range".into() })?;
    let (_, rect) = page_geometry(page);
    let size = [rect.width() as f32, rect.height() as f32];
    let dpi = effective_dpi(size, dpi, max_pixels);
    let uu = rect.width() / page.render_dimensions().0.max(1e-3) as f64;
    let scale = (dpi as f64 / 72.0 * uu) as f32;
    let pix = catch_unwind(AssertUnwindSafe(|| {
        hayro::render(
            page,
            &hayro::RenderCache::new(),
            &InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE },
        )
    }))
    .map_err(|_| OcrError::Page { page: index, reason: "the renderer panicked".into() })?;
    let (w, h) = (pix.width() as u32, pix.height() as u32);
    let image = GrayImage::from_rgba_premultiplied(w, h, pix.data_as_u8_slice())
        .ok_or_else(|| OcrError::Page { page: index, reason: "unexpected pixel data".into() })?;
    Ok(Rendered { image, dpi, size })
}

/// Recognize page `index`: render, prepare, recognize (and deskew), and
/// return the words in page space. `progress` gets 0..1.
pub fn ocr_page(
    engine: &Engine,
    doc: &Document,
    index: usize,
    opts: &PageOptions,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(f32),
) -> Result<OcrPage> {
    cancel.check()?;
    let rendered = render_page(doc, index, opts.dpi, opts.max_pixels)?;
    progress(0.1);
    let mut image = rendered.image;
    if opts.preprocess.contrast {
        image.contrast_stretch();
    }
    let pp = opts.preprocess;
    let first = engine.recognize(&image, &opts.language, cancel, &mut |f| progress(0.1 + 0.6 * f))?;
    let language = first.language.clone();
    let angle = first.text_angle;
    let mut lines = first.lines;
    if let Some(a) = angle.filter(|a| pp.deskew && a.abs() >= pp.min_skew && a.abs() <= pp.max_skew) {
        let (turned, back) = image.rotated(-a);
        let second = engine.recognize_with(&turned, &language, cancel, &mut |f| progress(0.7 + 0.3 * f))?;
        let (s1, s2) = (score_text(&lines, &language), score_text(&second.lines, &language));
        log::debug!("page {}: deskewed by {a:.2}°: score {s1:.1} -> {s2:.1}", index + 1);
        if s2 >= s1 {
            lines = second.lines;
            for w in lines.iter_mut().flat_map(|l| &mut l.words) {
                w.quad = map_quad(&w.quad, back);
            }
        }
    }
    progress(1.0);
    let to_page = pixel_to_page(rendered.dpi);
    let lines: Vec<Line> = lines
        .into_iter()
        .map(|mut l| {
            for w in &mut l.words {
                w.quad = map_quad(&w.quad, to_page);
            }
            unify_line_heights(&mut l);
            l
        })
        .collect();
    Ok(OcrPage {
        page: index,
        size: rendered.size,
        dpi: rendered.dpi,
        language,
        text_angle: angle.map(|a| a as f32),
        lines,
    })
}

/// What [`ocr_document`] did with a page.
#[derive(Debug, Clone, PartialEq)]
pub enum PageOutcome {
    Recognized(OcrPage),
    /// Not recognized (it has text, or the policy says no).
    Skipped(PageAnalysis),
}

/// Progress of [`ocr_document`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    /// The page being worked on (0-based page index).
    pub page: usize,
    /// It is the `done + 1`-th of `total` pages.
    pub done: usize,
    pub total: usize,
    /// Of the whole job, 0..1.
    pub fraction: f32,
}

/// Recognize `pages` (0-based) of `doc` as `opts.policy` says. With
/// [`LanguageChoice::Auto`] the language is chosen on the first page that
/// gives words and kept for the rest.
pub fn ocr_document(
    engine: &Engine,
    doc: &Document,
    pages: &[usize],
    opts: &PageOptions,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(&Progress),
) -> Result<Vec<(usize, PageOutcome)>> {
    let mut opts = opts.clone();
    let total = pages.len();
    let mut out = Vec::with_capacity(total);
    for (done, &index) in pages.iter().enumerate() {
        cancel.check()?;
        let base = done as f32 / total.max(1) as f32;
        progress(&Progress { page: index, done, total, fraction: base });
        let analysis = analyze_page(doc, index, &opts.heuristic)?;
        if !opts.policy.decide(&analysis, &opts.heuristic) {
            out.push((index, PageOutcome::Skipped(analysis)));
            continue;
        }
        let page = ocr_page(engine, doc, index, &opts, cancel, &mut |f| {
            progress(&Progress { page: index, done, total, fraction: base + f / total.max(1) as f32 })
        })?;
        if opts.language == LanguageChoice::Auto && page.word_count() > 0 {
            opts.language = LanguageChoice::Tag(page.language.clone());
        }
        out.push((index, PageOutcome::Recognized(page)));
    }
    progress(&Progress { page: pages.last().copied().unwrap_or(0), done: total, total, fraction: 1.0 });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdoc;

    #[test]
    fn dpi_is_reduced_for_huge_pages() {
        let a4 = [595.0, 842.0];
        assert_eq!(effective_dpi(a4, 300.0, 64 << 20), 300.0);
        // A0 at 300 dpi is 140 Mpx.
        let a0 = [2384.0, 3370.0];
        let d = effective_dpi(a0, 300.0, 64 << 20);
        let px = (a0[0] * d / 72.0) as f64 * (a0[1] * d / 72.0) as f64;
        assert!(d < 300.0 && px <= (64u64 << 20) as f64 * 1.001, "{d} {px}");
        // A banner: the side limit.
        let d = effective_dpi([200_000.0, 100.0], 300.0, u64::MAX);
        assert!(200_000.0 * d / 72.0 <= 32_767.5, "{d}");
        assert_eq!(effective_dpi(a4, f32::NAN, 64 << 20), 300.0);
        assert_eq!(effective_dpi(a4, 5000.0, u64::MAX), 1200.0);
        let m = pixel_to_page(300.0) * hayro_interpret::kurbo::Point::new(300.0, 600.0);
        assert!((m.x - 72.0).abs() < 1e-9 && (m.y - 144.0).abs() < 1e-9);
    }

    #[test]
    fn decisions() {
        let h = Heuristic::default();
        let scan = PageAnalysis { text_chars: 3, image_coverage: 0.9, has_ocr_layer: false };
        let text = PageAnalysis { text_chars: 2000, image_coverage: 0.9, has_ocr_layer: false };
        let blank = PageAnalysis { text_chars: 0, image_coverage: 0.0, has_ocr_layer: false };
        let done = PageAnalysis { has_ocr_layer: true, ..scan.clone() };
        assert!(scan.needs_ocr(&h));
        assert!(!text.needs_ocr(&h) && !blank.needs_ocr(&h) && !done.needs_ocr(&h));
        assert!(OcrPolicy::Always.decide(&text, &h));
        assert!(!OcrPolicy::Never.decide(&scan, &h));
        assert!(OcrPolicy::Auto.decide(&scan, &h));
    }

    #[test]
    fn coverage_text_and_rendering() {
        // Page 1: an image over the left half (200x400 px on 300x400 pt:
        // 48 dpi across, below the default minimum), page 2 the same image
        // over the whole page at 2400 px, page 3 text only.
        let img = GrayImage::new(40, 40, 0);
        let doc = testdoc::document(&[
            testdoc::Page { width: 300.0, height: 400.0, image: Some((img.clone(), [0.0, 0.0, 150.0, 400.0])), ..Default::default() },
            testdoc::Page { width: 30.0, height: 40.0, image: Some((img, [0.0, 0.0, 30.0, 40.0])), ..Default::default() },
            testdoc::Page { width: 300.0, height: 400.0, text: Some("Hello there, this is some ordinary page text."), ..Default::default() },
        ]);
        let h = Heuristic::default();
        let half = image_coverage(&doc, 0, 0.0).unwrap();
        assert!((half - 0.5).abs() < 0.02, "{half}");
        // 40 px over 150 pt is 19 dpi: not a scan.
        assert_eq!(image_coverage(&doc, 0, h.min_image_dpi).unwrap(), 0.0);
        let a = analyze_page(&doc, 1, &h).unwrap();
        assert_eq!(a.text_chars, 0);
        assert!(a.image_coverage > 0.99);
        assert!(a.needs_ocr(&h));
        let t = analyze_page(&doc, 2, &h).unwrap();
        assert!(t.text_chars > 30 && t.image_coverage == 0.0 && !t.needs_ocr(&h), "{t:?}");
        assert!(image_coverage(&doc, 7, 0.0).is_err());

        // Rendering: the black image fills page 2.
        let r = render_page(&doc, 1, 144.0, 64 << 20).unwrap();
        assert_eq!((r.image.width, r.image.height), (60, 80));
        assert_eq!(r.size, [30.0, 40.0]);
        assert!(r.image.data.iter().all(|&v| v < 40), "{:?}", &r.image.data[..8]);
        let r = render_page(&doc, 0, 72.0, 64 << 20).unwrap();
        assert!(r.image.get(10, 200) < 40 && r.image.get(290, 200) > 250);
    }

    #[test]
    fn rendering_honours_rotation_and_user_unit() {
        let img = GrayImage::new(20, 20, 0);
        // Image in the bottom-left corner of user space; /Rotate 90 shows it
        // top-left; /UserUnit 2 doubles the page.
        let doc = testdoc::document(&[testdoc::Page {
            width: 100.0,
            height: 50.0,
            rotate: 90,
            user_unit: 2.0,
            image: Some((img, [0.0, 0.0, 10.0, 10.0])),
            ..Default::default()
        }]);
        let r = render_page(&doc, 0, 72.0, 64 << 20).unwrap();
        assert_eq!(r.size, [100.0, 200.0]);
        assert_eq!((r.image.width, r.image.height), (100, 200));
        // 10 user units = 20 points = 20 pixels at 72 dpi, top-left.
        assert!(r.image.get(5, 5) < 40, "{}", r.image.get(5, 5));
        assert!(r.image.get(30, 5) > 250 && r.image.get(5, 190) > 250);
    }
}
