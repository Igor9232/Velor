//! One print job: the pages chosen (range, then odd/even, reversed, or the
//! current view), imposed on sheet sides (`impose.rs`: one per sheet, n-up,
//! booklet, poster), in the order copies need, each page loaded complete
//! through the document, placed, rasterized in bands and sent to the
//! target. Device independent: the same code drives a printer, the
//! in-memory sheets of the tests and `--print-test`, and the print preview.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfrust_core::kurbo::Rect;
use pdfrust_core::PageSource;
use pdfrust_scene::{Document, PageList};

use super::color::ColorFix;
use super::device::Target;
use super::impose::{self, Side};
use super::layout::{place_frame, place_source, AnnotMode, Layout, Options, Output, Paper, Placement, Source};
use super::raster::{Banding, RasterStats, Rasterizer};
use super::vector::Reason;
use super::{text, PrintError};

#[derive(Clone)]
pub struct JobSpec {
    pub doc: Arc<Document>,
    /// 0-based pages of the chosen range, in print order.
    pub pages: Vec<usize>,
    /// Copies the program makes (1 when the printer driver makes them).
    pub copies: u32,
    pub collate: bool,
    pub options: Options,
    /// `None`: [`Banding::for_size`].
    pub banding: Option<Banding>,
    /// The printer prints both sides: copies keep sheets together.
    pub duplex: bool,
    /// The current view: page and its visible part (page space), printed
    /// instead of `pages` with [`Options::current_view`].
    pub view: Option<(usize, Rect)>,
}

impl JobSpec {
    pub fn new(doc: Arc<Document>, pages: Vec<usize>, options: Options) -> Self {
        JobSpec { doc, pages, copies: 1, collate: true, options, banding: None, duplex: false, view: None }
    }

    /// The pages printed, in order.
    pub fn printed_pages(&self) -> Vec<usize> {
        if let (true, Some((p, _))) = (self.options.current_view, self.view) {
            return vec![p];
        }
        impose::select_pages(&self.pages, self.options.page_set, self.options.reverse)
    }

    fn layout(&self) -> Layout {
        if self.options.current_view && self.view.is_some() {
            Layout::Single
        } else {
            self.options.layout
        }
    }

    /// What of page `p` is printed. Page space (`Document::page_size`, the
    /// page list) is in points with `/UserUnit` already applied, so the
    /// source's unit is 1: applying the page's `/UserUnit` here again would
    /// print a `/UserUnit 2` page at twice its size.
    pub fn source(&self, p: usize) -> Source {
        let mut s = Source::page(self.doc.page_size(p), 1.0);
        if let (true, Some((vp, r))) = (self.options.current_view, self.view) {
            let r = r.intersect(s.src);
            if vp == p && r.width() > 0.5 && r.height() > 0.5 {
                s.src = r;
            }
        }
        s
    }

    /// The sheet sides on `paper` and the order they are printed in
    /// (`None`: a blank side).
    pub fn plan(&self, paper: &Paper) -> (Vec<usize>, Vec<Side>, Vec<Option<usize>>) {
        let pages = self.printed_pages();
        let sources: Vec<Source> = pages.iter().map(|&p| self.source(p)).collect();
        let layout = self.layout();
        let sides = impose::plan(&layout, &sources, paper, self.options.auto_rotate);
        let collate = self.collate || impose::forces_collation(&layout);
        let seq = impose::copy_sequence(sides.len(), self.copies, collate, self.duplex);
        (pages, sides, seq)
    }

    /// The pages of every sheet side in print order (one page per side for
    /// single-page layouts); for logs and tests.
    #[allow(dead_code)]
    pub fn sheets(&self, paper: &Paper) -> Vec<Vec<usize>> {
        let (pages, sides, seq) = self.plan(paper);
        seq.iter()
            .map(|s| match s.map(|i| &sides[i]) {
                None => Vec::new(),
                Some(Side::Single { index, .. }) => vec![pages[*index]],
                Some(Side::Cells(c)) => c.iter().map(|c| pages[c.index]).collect(),
            })
            .collect()
    }

    pub fn color_fix(&self) -> ColorFix {
        ColorFix { black: self.options.pure_black.then_some(super::color::K100_FALLBACK), grayscale: self.options.grayscale }
    }
}

/// What the library prints for an [`AnnotMode`] of the dialog (Acrobat's
/// "Document" is the page with its form fields, without comments).
pub fn annotation_filter(mode: AnnotMode) -> pdfrust_scene::AnnotationFilter {
    use pdfrust_scene::AnnotationFilter as F;
    match mode {
        AnnotMode::Document => F::DocumentAndForms,
        AnnotMode::DocumentAndMarkups => F::All,
        AnnotMode::FormFieldsOnly => F::FormFieldsOnly,
    }
}

/// The document as printed (`Document::for_print_with`): annotations are
/// drawn as their Print flag says (NoView ones included, those without
/// Print left out) and as `annots` chooses, layers in their print state,
/// at full detail (no screen level of detail), never in a reading mode's
/// colours (the reader's night or sepia view prints as the document is).
/// Falls back to the document as viewed if that fails.
pub fn print_document(doc: &Arc<Document>, annots: AnnotMode) -> Arc<Document> {
    let plain = crate::docview::without_recolor(doc);
    let options = pdfrust_scene::PrintOptions { annotations: annotation_filter(annots), simplify: false };
    match plain.for_print_with(&options) {
        Ok(d) => d,
        Err(e) => {
            log::warn!("print: no print-mode document ({e}); printing as viewed");
            plain
        }
    }
}

/// A page as it is printed, from a [`print_document`] (which applies the
/// [`AnnotMode`]).
pub fn load_for_print(doc: &Document, page: usize, _annots: AnnotMode) -> Result<Arc<PageList>, PrintError> {
    // Complete (all images decoded), never a draft.
    doc.load_page_list(page).map_err(|e| PrintError::Failed(crate::l10n::Text::fill(text::T::ErrPage, &[&(page + 1), &e])))
}

/// How one page of a sheet side was printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CellOutput {
    /// As an image (the raster path).
    #[default]
    Image,
    /// As vector drawing commands, with `overlays` rectangles printed as
    /// images over them (for the reason `part`).
    Vector { overlays: u16, part: Option<Reason> },
    /// Vector output was asked for; the page printed as an image instead.
    Fallback(Reason),
}

/// What happened to one page on one sheet side.
#[derive(Debug, Clone, Copy)]
pub struct SheetReport {
    pub page: usize,
    pub placement: Option<Placement>,
    pub load: Duration,
    pub raster: RasterStats,
    pub total: Duration,
    pub output: CellOutput,
}

/// The page last loaded: copies and repeated pages reuse it. Never more
/// than one page is held.
#[derive(Default)]
struct Loader {
    loaded: Option<(usize, Arc<PageList>)>,
}

impl Loader {
    fn load(&mut self, spec: &JobSpec, page: usize) -> Result<(Arc<PageList>, Duration), PrintError> {
        let t0 = Instant::now();
        if let Some((p, l)) = &self.loaded {
            if *p == page {
                return Ok((l.clone(), Duration::ZERO));
            }
        }
        // Free the previous page before loading the next.
        drop(self.loaded.take());
        let l = load_for_print(&spec.doc, page, spec.options.annots)?;
        self.loaded = Some((page, l.clone()));
        Ok((l, t0.elapsed()))
    }
}

/// Run the job. `progress(side, sides)` is called before each sheet side
/// (0-based); `cancel` is checked between strips. `only`: print just that
/// side of the sequence (previews). Returns the sides printed.
pub fn run(
    spec: &JobSpec,
    target: &mut dyn Target,
    raster: &mut Rasterizer,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(usize, usize),
    report: &mut dyn FnMut(&SheetReport),
) -> Result<usize, PrintError> {
    run_some(spec, target, raster, cancel, None, progress, report)
}

#[allow(clippy::too_many_arguments)]
pub fn run_some(
    spec: &JobSpec,
    target: &mut dyn Target,
    raster: &mut Rasterizer,
    cancel: &AtomicBool,
    only: Option<usize>,
    progress: &mut dyn FnMut(usize, usize),
    report: &mut dyn FnMut(&SheetReport),
) -> Result<usize, PrintError> {
    let paper = target.paper();
    if paper.printable.0 <= 0 || paper.printable.1 <= 0 {
        return Err(PrintError::Failed(crate::l10n::Text::get(text::T::ErrNoPaper).to_owned()));
    }
    let (pages, sides, seq) = spec.plan(&paper);
    if seq.is_empty() {
        return Err(PrintError::Failed(crate::l10n::Text::get(text::T::ErrNoPages).to_owned()));
    }
    raster.fix = spec.color_fix();
    let cancelled = || cancel.load(Ordering::Relaxed);
    let mut loader = Loader::default();
    let mut printed = 0;
    for (i, side) in seq.iter().enumerate() {
        if only.is_some_and(|o| o != i) {
            continue;
        }
        if cancelled() {
            return Err(PrintError::Cancelled);
        }
        progress(i, seq.len());
        let t0 = Instant::now();
        let side = side.map(|k| &sides[k]);
        // Mixed orientations: turn the paper (driver) rather than the page,
        // where the printer allows it.
        if let Some(Side::Single { source, .. }) = side {
            if spec.options.auto_rotate && target.can_switch_orientation() {
                let (w, h) = source.size_pt();
                if (w - h).abs() > 1e-6 && (w > h) != target.paper().landscape() {
                    target.set_orientation(w > h)?;
                }
            }
        }
        let cells = side.map(|s| placements(spec, &target.paper(), &pages, s)).unwrap_or_default();
        target.begin_page()?;
        let vector = spec.options.output == Output::Automatic && target.gdi().is_some();
        if vector {
            #[cfg(windows)]
            vector_side(spec, target, raster, &cells, &mut loader, &cancelled, report)?;
        } else {
            for (page, placement, border) in cells {
                let mut st = RasterStats::default();
                let t1 = Instant::now();
                let mut load_t = Duration::ZERO;
                if let Some(p) = &placement {
                    let (list, lt) = loader.load(spec, page)?;
                    load_t = lt;
                    let banding = spec.banding.unwrap_or_else(|| Banding::for_size(p.raster.0, p.raster.1));
                    st = raster.page(&list, p, banding, border, &cancelled, &mut |band| target.band(p, band))?;
                }
                report(&SheetReport { page, placement, load: load_t, raster: st, total: t1.elapsed(), output: CellOutput::Image });
            }
        }
        target.end_page()?;
        printed += 1;
        log::debug!("print: side {} in {:.0} ms", i + 1, t0.elapsed().as_secs_f64() * 1e3);
    }
    Ok(printed)
}

/// One sheet side as vector output (`vector.rs`, `gdi.rs`): first the
/// searchable text layer of every page with the paper over it, then each
/// page as drawing commands with its raster regions over them, or, where
/// the plan says so, as the raster path prints it.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn vector_side(
    spec: &JobSpec,
    target: &mut dyn Target,
    raster: &mut Rasterizer,
    cells: &[(usize, Option<Placement>, bool)],
    loader: &mut Loader,
    cancelled: &dyn Fn() -> bool,
    report: &mut dyn FnMut(&SheetReport),
) -> Result<(), PrintError> {
    use super::{gdi, vector};
    let fail = |m: String| PrintError::Failed(crate::l10n::Text::fill(text::T::ErrDrawing, &[&m]));
    let Some(hdc) = target.gdi() else { return Err(fail("no device context".into())) };
    // The text layer goes under everything, then the paper over it.
    let mut covered = Vec::new();
    for (page, placement, _) in cells {
        let Some(p) = placement else { continue };
        if cancelled() {
            return Err(PrintError::Cancelled);
        }
        match spec.doc.page_text(*page) {
            Ok(t) => {
                let runs = vector::text_runs(&t);
                if runs.is_empty() {
                    continue;
                }
                // Invisible either way: a failure only costs searchability.
                match gdi::text_layer(hdc, &runs, vector::page_to_device(p), p.dest) {
                    Ok(()) => {}
                    Err(e) => log::warn!("print: no text layer for page {}: {e}", page + 1),
                }
                covered.push(p.dest);
            }
            Err(e) => log::debug!("print: no text for page {}: {e}", page + 1),
        }
    }
    for r in covered {
        gdi::cover(hdc, r).map_err(fail)?;
    }
    let fix = raster.measured_fix();
    for (page, placement, border) in cells {
        if cancelled() {
            return Err(PrintError::Cancelled);
        }
        let t1 = Instant::now();
        let (mut st, mut load_t, mut output) = (RasterStats::default(), Duration::ZERO, CellOutput::Image);
        if let Some(p) = placement {
            let (list, lt) = loader.load(spec, *page)?;
            load_t = lt;
            let plan = vector::plan_page(&list, p, &fix);
            match plan.whole {
                Some(reason) => {
                    let banding = spec.banding.unwrap_or_else(|| Banding::for_size(p.raster.0, p.raster.1));
                    st = raster.page(&list, p, banding, *border, cancelled, &mut |band| target.band(p, band))?;
                    output = CellOutput::Fallback(reason);
                }
                None => {
                    let mut overlays = Vec::with_capacity(plan.overlays.len());
                    for r in &plan.overlays {
                        let dib = raster.region(&list, p, r, cancelled)?;
                        overlays.push(gdi::Overlay { dest: vector::raster_to_device(p, r), width: r.w() as u32, height: r.h() as u32, dib });
                    }
                    let frame = border.then(|| {
                        let bw = (p.dest.w() as f64 / p.raster.0.max(1) as f64).round() as i32;
                        let bh = (p.dest.h() as f64 / p.raster.1.max(1) as f64).round() as i32;
                        (bw.max(1), bh.max(1))
                    });
                    let Some(hdc) = target.gdi() else { return Err(fail("no device context".into())) };
                    gdi::draw_cell(hdc, &plan.ops, p.dest, &overlays, frame).map_err(fail)?;
                    st.renders = overlays.len() as u32;
                    output = CellOutput::Vector { overlays: plan.overlays.len().min(u16::MAX as usize) as u16, part: plan.part };
                }
            }
            log::debug!("print: page {} {:?}, {:?}", page + 1, output, plan.stats);
        }
        report(&SheetReport { page: *page, placement: *placement, load: load_t, raster: st, total: t1.elapsed(), output });
    }
    Ok(())
}

/// What goes on a sheet side on `paper`: (page, placement, border).
pub fn placements(spec: &JobSpec, paper: &Paper, pages: &[usize], side: &Side) -> Vec<(usize, Option<Placement>, bool)> {
    let (d, px) = spec.options.quality.limits();
    match side {
        Side::Single { index, source } => vec![(pages[*index], place_source(source, paper, &spec.options, d, px), false)],
        Side::Cells(c) => c.iter().map(|c| (pages[c.index], place_frame(&c.source, c.quarter, c.frame, c.clip, paper, d, px), c.border)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print::layout::Scaling;

    /// A `/UserUnit 2` page with MediaBox [0 0 100 200] prints at its
    /// physical size, 200 x 400 pt, at actual size: the unit is applied
    /// once (by page space), not again by the print job.
    #[test]
    fn user_unit_page_prints_at_physical_size() {
        let bytes = crate::print::raster::one_page_pdf_with("", 100, 200, "/UserUnit 2");
        let doc = Document::from_bytes(Arc::new(bytes)).expect("parse");
        let opts = Options { scaling: Scaling::Actual, auto_rotate: false, centre: false, ..Default::default() };
        let spec = JobSpec::new(doc, vec![0], opts);
        let s = spec.source(0);
        let (w, h) = s.size_pt();
        assert!((w - 200.0).abs() < 1e-6 && (h - 400.0).abs() < 1e-6, "{w} x {h} pt");
        // On A4 at 72 dpi, at actual size: 200 x 400 device pixels, and the
        // page's far corner (page space) lands on the far raster corner.
        let paper = Paper::simulated(210.0, 297.0, 72.0, 5.0);
        let (d, px) = opts.quality.limits();
        let p = place_source(&s, &paper, &opts, d, px).expect("placed");
        assert_eq!((p.page.w(), p.page.h()), (200, 400));
        let c = p.page_to_raster * pdfrust_core::kurbo::Point::new(200.0, 400.0);
        assert!((c.x - p.raster.0 as f64).abs() < 1e-6 && (c.y - p.raster.1 as f64).abs() < 1e-6, "{c:?}");
    }
}
