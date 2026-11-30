//! Print-production tools: page boxes, output preview (separations with
//! overprint, ink coverage) and document information for print shops.
//!
//! Nothing here runs unless asked for: these are separate entry points on
//! [`Document`] that interpret a page with devices of their own. The normal
//! display list, tile engine and pixels are not affected.

pub mod boxes;
mod cmyk;
mod color;
pub mod fixup;
pub mod info;
pub mod inspect;
pub mod measure;
pub mod preflight;
pub mod proof;
mod raster;
pub mod sep;

#[cfg(test)]
mod testdoc;
#[cfg(test)]
mod tests;

use hayro_interpret::interpret_page;
use pdfrust_core::kurbo::{Affine, Rect};
use pdfrust_core::{PageSource, SourceError};

pub use boxes::{pt_to_mm, BoxKind, Geometry, PageBox, PageBoxes};
pub use info::{FontInfo, IccInfo, ImageInfo, OutputIntent, PrintInfo, LOW_PPI};
pub use cmyk::ProofIntent;
pub use color::{build_display_lut, delta_e, DisplayLut, DISPLAY_LUT_SIZE, GAMUT_DELTA_E};
pub use inspect::{
    ColorDesc, FontDesc, GroupDesc, HitObject, ImageDesc, InspectCache, ObjectKind, OverprintDesc, PageObjects, PaintDesc,
};
pub use measure::{
    angle_at, angle_between, format_value, polygon_area, polygon_perimeter, FractionStyle, Measure, MeasureContext, Measurement,
    NumberFormat, SnapIndex, SnapKind, SnapPoint, Viewport,
};
pub use fixup::{fix_content, marks_overlay, ColorConverter, FixupContext, FixupResult, Fixups, MarkOptions, ResourceAdd};
pub use preflight::{Check, Finding, PreflightProfile, PreflightReport, Severity};
pub use proof::{OutputProfile, ProofOptions, SoftProof};
pub use sep::{AltSpace, Notes, OutputSettings, PlateInfo, SepCache, SepRequest, Separations, SpotAlternate};

use crate::Document;

impl Document {
    /// The page boxes and `/UserUnit` of page `index` (cheap: reads the page
    /// dictionary only).
    pub fn page_boxes(&self, index: usize) -> Option<PageBoxes> {
        let pages = self.pdf.pages();
        let page = pages.get(index)?;
        Some(boxes::page_boxes(page, self.page_size(index)))
    }

    /// Rasterize `req.region` of a page into separations (see `sep.rs`):
    /// one plane per ink, with overprint. Interprets the page; for a
    /// background thread. `cancel` is polled between drawing operations; a
    /// cancelled render returns what was drawn so far with
    /// `Notes::cancelled`.
    pub fn separations(&self, req: &SepRequest, cache: &mut SepCache, cancel: &dyn Fn() -> bool) -> Result<Separations, SourceError> {
        let size = self.page_size(req.page);
        let page_rect = Rect::new(0.0, 0.0, size.width, size.height);
        let region = req.region.intersect(page_rect);
        if region.width() <= 0.0 || region.height() <= 0.0 || !(req.scale > 0.0) {
            return Err(SourceError::Page { page: req.page, reason: "empty output preview region".into() });
        }
        let mut scale = req.scale;
        let area = region.width() * region.height();
        let max = req.max_pixels.max(1024) as f64;
        if area * scale * scale > max {
            scale = (max / area).sqrt();
        }
        if !scale.is_finite() || !(scale > 0.0) {
            return Err(SourceError::Page { page: req.page, reason: "invalid output preview scale".into() });
        }
        let width = ((region.width() * scale).ceil() as u32).max(1);
        let height = ((region.height() * scale).ceil() as u32).max(1);
        let dev = Affine::scale(scale) * Affine::translate((-region.x0, -region.y0));
        if !cache.has_converter() {
            cache.make_converter(output_profile(&self.pdf));
        }
        let (plates, planes, notes, gamut) = self.with_page(req.page, |page, ctx| {
            // Every plate of the page first, so `All` (registration) reaches
            // spot plates that are painted after it.
            if cache.first_scan(req.page) {
                sep::scan_plates(page, ctx, cache);
            }
            let mut device = sep::SepDevice::new(width, height, dev, cache, cancel);
            interpret_page(page, ctx, &mut device);
            device.finish_all()
        })?;
        let tac_max = Separations::compute_max_tac(&planes, width as usize * height as usize);
        Ok(Separations { page: req.page, region, scale, width, height, plates, planes, notes, tac_max, gamut })
    }

    /// The CMYK profile of the document's output intent (a `GTS_PDFX`
    /// intent first), for soft proofing; `None` without a usable one.
    pub fn output_intent_profile(&self) -> Option<OutputProfile> {
        OutputProfile::from_icc(output_profile(&self.pdf)?).ok()
    }

    /// Gather [`PrintInfo`] for the whole document, page by page
    /// (interprets every page without decoding images). `progress` is
    /// called with the partial result every few pages; `cancel` is polled
    /// between pages.
    pub fn print_info(&self, progress: &dyn Fn(&PrintInfo), cancel: &dyn Fn() -> bool) -> PrintInfo {
        let mut out = PrintInfo::default();
        info::document_level(&self.pdf, &mut out);
        let n = self.page_count();
        out.pages_total = n;
        let mut gather = info::Gather::default();
        let mut fonts = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut last = std::time::Instant::now();
        for i in 0..n {
            if cancel() {
                break;
            }
            let size = self.page_size(i);
            let _ = self.with_page(i, |page, ctx| {
                let b = boxes::page_boxes(page, size);
                out.geometry.push(b.geometry());
                // The context's transform already includes `/UserUnit`.
                info::page_info(page, ctx, i, 1.0, &mut gather, &mut fonts, &mut seen);
            });
            out.pages_done = i + 1;
            if i + 1 == n || last.elapsed().as_millis() >= 150 {
                fill(&mut out, &gather, &fonts);
                progress(&out);
                last = std::time::Instant::now();
            }
        }
        fill(&mut out, &gather, &fonts);
        out
    }
}

/// The CMYK profile of the document's output intent (a `GTS_PDFX` intent
/// first, then any other), if there is one.
fn output_profile(pdf: &hayro_interpret::hayro_syntax::Pdf) -> Option<Vec<u8>> {
    use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Stream};
    let xref = pdf.xref();
    let catalog = xref.get::<Dict<'_>>(xref.root_id())?;
    let intents = catalog.get::<Array<'_>>(b"OutputIntents")?;
    let mut found: Option<(bool, Vec<u8>)> = None;
    for oi in intents.iter::<Dict<'_>>() {
        let pdfx = oi.get::<Name<'_>>(b"S").is_some_and(|n| n.as_str() == "GTS_PDFX");
        let Some(data) = oi.get::<Stream<'_>>(b"DestOutputProfile").and_then(|s| s.decoded().ok()) else { continue };
        if data.get(16..20) != Some(b"CMYK") {
            continue;
        }
        if found.as_ref().is_none_or(|f| pdfx && !f.0) {
            found = Some((pdfx, data.to_vec()));
        }
    }
    found.map(|f| f.1)
}

fn fill(out: &mut PrintInfo, g: &info::Gather, fonts: &[FontInfo]) {
    let mut cs: Vec<(String, usize)> = g.color_spaces.iter().filter(|(_, n)| **n > 0).map(|(k, v)| (k.clone(), *v)).collect();
    cs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out.color_spaces = cs;
    out.spot_colors = g.spots.clone();
    out.group_spaces = g.group_spaces.clone();
    out.images = g.images.clone();
    out.images_truncated = g.images_truncated;
    out.fonts = fonts.to_vec();
}
