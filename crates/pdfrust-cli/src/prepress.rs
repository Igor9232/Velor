//! Print-production commands: `gen-print-test`, `separations`, `print-info`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Result, anyhow};
use pdfrust_core::PageSource;
use pdfrust_core::kurbo::Rect;
use pdfrust_scene::Document;
use pdfrust_scene::prepress::{BoxKind, SepCache, SepRequest};

#[path = "../../pdfrust-scene/src/prepress/testdoc.rs"]
mod testdoc;

/// Write the print test document (boxes, spot colours, overprint, a low
/// resolution image, an output intent).
pub fn gen_print_test(out: &Path) -> Result<()> {
    std::fs::write(out, testdoc::print_pdf())?;
    println!("{}", out.display());
    Ok(())
}

/// Separate a page at `scale` pixels per point; with `out`, write the
/// composite and every plate as PNGs named `OUT-composite.png`,
/// `OUT-<plate>.png`.
pub fn separations(input: &Path, page: usize, scale: f32, out: Option<&Path>) -> Result<()> {
    let doc = Document::open(input)?;
    if page >= doc.page_count() {
        return Err(anyhow!("page {} out of range", page + 1));
    }
    let size = doc.page_size(page);
    let mut cache = SepCache::new();
    let req = SepRequest { page, region: Rect::new(0.0, 0.0, size.width, size.height), scale: scale as f64, max_pixels: 16 << 20 };
    let t = Instant::now();
    let s = doc.separations(&req, &mut cache, &|| false)?;
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    println!("page {}: {}x{} px at {:.3} px/pt in {ms:.0} ms", page + 1, s.width, s.height, s.scale);
    for (p, plane) in s.plates.iter().zip(&s.planes) {
        let n = plane.len().max(1);
        let used = plane.iter().filter(|v| **v > 0).count();
        let mean = plane.iter().map(|v| *v as f64).sum::<f64>() / n as f64 / 2.55;
        println!("  {:<24} ink on {:5.1} % of the area, mean {:5.1} %", p.name, used as f64 * 100.0 / n as f64, mean);
    }
    println!("  max total area coverage {:.0} %", s.max_tac());
    println!("  notes: {:?}", s.notes);
    if let Some(prefix) = out {
        let shown = vec![true; s.plates.len()];
        let write = |name: &str, rgba: &[u8]| -> Result<()> {
            let path = PathBuf::from(format!("{}-{name}.png", prefix.display()));
            crate::write_png(&path, s.width, s.height, rgba)?;
            println!("  -> {}", path.display());
            Ok(())
        };
        write("composite", &s.render_rgba(&shown, false, None))?;
        write("tac300", &s.render_rgba(&shown, false, Some(300.0)))?;
        for (i, p) in s.plates.iter().enumerate() {
            let only: Vec<bool> = (0..s.plates.len()).map(|k| k == i).collect();
            let safe: String = p.name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            write(&safe, &s.render_rgba(&only, true, None))?;
        }
    }
    Ok(())
}

/// Print the print-production information of a document.
pub fn print_info(input: &Path) -> Result<()> {
    let doc = Document::open(input)?;
    let t = Instant::now();
    let info = doc.print_info(&|_| {}, &|| false);
    println!("gathered in {:.0} ms ({} pages)", t.elapsed().as_secs_f64() * 1000.0, info.pages_done);
    println!("PDF {}  PDF/X {:?} {:?}  trapped {:?}", info.pdf_version, info.pdfx_version, info.pdfx_conformance, info.trapped);
    for oi in &info.output_intents {
        println!("output intent {} {:?} {:?} {:?} profile {:?}", oi.subtype, oi.condition_identifier, oi.condition, oi.info, oi.profile);
    }
    if let Some(b) = doc.page_boxes(0) {
        for k in BoxKind::ALL {
            let x = b.get(k);
            let (w, h) = x.size_mm(b.user_unit);
            println!("page 1 {k:?}: {w:.1} x {h:.1} mm{}{}", if x.explicit { "" } else { " (default)" }, if b.outside_page(x) { " (outside the crop box)" } else { "" });
        }
        println!("page 1 /UserUnit {} /Rotate {}", b.user_unit, b.rotate);
    }
    println!("fonts ({}, {} not embedded):", info.fonts.len(), info.unembedded_fonts());
    for f in &info.fonts {
        println!("  {} ({}){}{}", f.name, f.subtype, if f.embedded { "" } else { " NOT EMBEDDED" }, if f.subset { " subset" } else { "" });
    }
    println!("images ({} placements, {} below 150 ppi):", info.images.len(), info.low_res_images());
    for i in &info.images {
        println!(
            "  page {} {}x{} px, {:.1} x {:.1} mm, {:.0} x {:.0} ppi, {} {:?}{}",
            i.page + 1,
            i.pixels.0,
            i.pixels.1,
            i.size_mm.0,
            i.size_mm.1,
            i.ppi.0,
            i.ppi.1,
            i.color_space,
            i.bits,
            if i.low_res() { " LOW" } else { "" }
        );
    }
    println!("colour spaces: {:?}", info.color_spaces);
    println!("spot colours: {:?}", info.spot_colors);
    Ok(())
}
