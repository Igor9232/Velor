//! Vector output against the raster path, pixel by pixel, on memory DCs
//! (no printer involved), and the "Microsoft Print to PDF" experiment
//! (`#[ignore]`d).
//!
//! The comparison metric. GDI does not anti-alias: an edge pixel is either
//! in or out (pixel-centre rule), where the renderer gives it its coverage.
//! Both sheets are blurred with a 5x5 box (about 0.4 mm at 300 dpi, far
//! below what a reader sees) and compared per channel:
//!
//! * an edge that both draw at the same place differs by at most half a
//!   pixel's coverage on one pixel of each 5-pixel window: at most
//!   255 * 0.5 * 5 / 25 = 25.5 levels after the blur (51 for the two
//!   edges of a feature one pixel wide that both round the same way);
//! * a missing or extra feature one pixel wide, or an edge one whole pixel
//!   off, shows as 51 levels or more along all of its length.
//!
//! So: the worst blurred difference stays below [`MAX_BLURRED`] (a couple
//! of isolated corners may reach it), at most [`MAX_SHARE`] of the pixels
//! differ by more than [`NOTICE`] after the blur, and the total ink (sum of
//! darkness) agrees within [`MAX_INK`] (strokes that are systematically too
//! thick or thin, or text a weight off, fail this). 5 %: a page of heavy
//! rules (`rotated.pdf`: a 6.55-pixel frame drawn 7 pixels wide, hairline
//! outlines rounded to whole pixels) measures 3.3 %.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::device::MemoryTarget;
use super::job::{self, CellOutput, JobSpec};
use super::layout::{Options, Output, Paper};
use super::raster::Rasterizer;
use super::vector::Reason;

const MAX_BLURRED: f64 = 64.0;
const NOTICE: f64 = 26.0;
const MAX_SHARE: f64 = 0.002;
const MAX_INK: f64 = 0.05;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn gpu() -> Option<pdfrust_render::Gpu> {
    match pdfrust_render::Gpu::headless() {
        Ok(g) => Some(g),
        Err(e) => {
            eprintln!("skipped: no GPU ({e})");
            None
        }
    }
}

/// A one-page PDF of `w x h` pt from raw objects: `content`, page
/// resources `resources`, and objects 5, 6, ... (`extra`).
pub fn pdf(content: &str, w: u32, h: u32, resources: &str, extra: &[Vec<u8>]) -> Vec<u8> {
    let mut objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << {resources} >> /Contents 4 0 R >>").into_bytes(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
    ];
    objs.extend(extra.iter().cloned());
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut o = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    o.extend_from_slice(data);
    o.extend_from_slice(b"\nendstream");
    o
}

/// The sheet of page `page` printed with `output` (memory DC, GDI drawn).
fn sheet(r: &mut Rasterizer, doc: &Arc<pdfrust_scene::Document>, page: usize, paper: Paper, output: Output, o: Options) -> (Vec<u8>, (u32, u32), Vec<CellOutput>) {
    let mut t = MemoryTarget::new(paper);
    t.keep = true;
    t.gdi = true;
    let spec = JobSpec::new(job::print_document(doc, o.annots), vec![page], Options { output, ..o });
    let mut outs = Vec::new();
    job::run(&spec, &mut t, r, &AtomicBool::new(false), &mut |_, _| {}, &mut |rep| outs.push(rep.output)).unwrap();
    (t.sheets.remove(0), t.sizes[0], outs)
}

#[derive(Debug, Clone, Copy)]
pub struct Diff {
    pub max_blurred: f64,
    pub share: f64,
    pub ink: f64,
    pub raw_differ: f64,
}

/// [`Diff`] of two RGBA images (see the module comment).
pub fn compare(a: &[u8], b: &[u8], w: u32, h: u32) -> Diff {
    let (w, h) = (w as usize, h as usize);
    const R: isize = 2;
    // Summed-area tables per channel.
    let table = |img: &[u8], c: usize| {
        let mut s = vec![0u64; (w + 1) * (h + 1)];
        for y in 0..h {
            let mut row = 0u64;
            for x in 0..w {
                row += img[(y * w + x) * 4 + c] as u64;
                s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + row;
            }
        }
        s
    };
    let mean = |s: &[u64], x: usize, y: usize| {
        let x0 = (x as isize - R).max(0) as usize;
        let y0 = (y as isize - R).max(0) as usize;
        let x1 = (x as isize + R + 1).min(w as isize) as usize;
        let y1 = (y as isize + R + 1).min(h as isize) as usize;
        let sum = s[y1 * (w + 1) + x1] + s[y0 * (w + 1) + x0] - s[y0 * (w + 1) + x1] - s[y1 * (w + 1) + x0];
        sum as f64 / ((x1 - x0) * (y1 - y0)) as f64
    };
    let (mut worst, mut over) = (0.0f64, 0usize);
    let mut per_pixel = vec![0.0f64; w * h];
    for c in 0..3 {
        let (sa, sb) = (table(a, c), table(b, c));
        for y in 0..h {
            for x in 0..w {
                let d = (mean(&sa, x, y) - mean(&sb, x, y)).abs();
                let p = &mut per_pixel[y * w + x];
                *p = p.max(d);
            }
        }
    }
    for d in &per_pixel {
        worst = worst.max(*d);
        over += (*d > NOTICE) as usize;
    }
    let ink = |img: &[u8]| img.chunks_exact(4).map(|p| (765 - p[0] as u32 - p[1] as u32 - p[2] as u32) as f64).sum::<f64>();
    let (ia, ib) = (ink(a), ink(b));
    let raw = a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(p, q)| p[..3] != q[..3]).count();
    Diff { max_blurred: worst, share: over as f64 / (w * h) as f64, ink: if ia > 0.0 { (ia - ib).abs() / ia } else { ib }, raw_differ: raw as f64 / (w * h) as f64 }
}

fn dump(name: &str, w: u32, h: u32, raster: &[u8], vector: &[u8]) {
    if let Ok(dir) = std::env::var("PDFRUST_VECTOR_DUMP") {
        let dir = PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&dir);
        let _ = pdfrust_render::readback::save_png(&dir.join(format!("{name}-raster.png")), w, h, raster);
        let _ = pdfrust_render::readback::save_png(&dir.join(format!("{name}-vector.png")), w, h, vector);
        let diff: Vec<u8> = raster
            .chunks_exact(4)
            .zip(vector.chunks_exact(4))
            .flat_map(|(p, q)| {
                let d = (0..3).map(|i| p[i].abs_diff(q[i])).max().unwrap();
                [255 - d, 255 - d, 255, 255]
            })
            .collect();
        let _ = pdfrust_render::readback::save_png(&dir.join(format!("{name}-diff.png")), w, h, &diff);
    }
}

/// Print `doc`'s page through both paths and compare; returns the diff and
/// what the vector job did.
fn both(r: &mut Rasterizer, name: &str, doc: &Arc<pdfrust_scene::Document>, page: usize, paper: Paper) -> (Diff, Vec<CellOutput>) {
    let o = Options { auto_rotate: false, pure_black: false, ..Default::default() };
    let (raster, size, outs) = sheet(r, doc, page, paper, Output::Image, o);
    assert!(outs.iter().all(|o| *o == CellOutput::Image));
    let (vector, size2, outs) = sheet(r, doc, page, paper, Output::Automatic, o);
    assert_eq!(size, size2);
    dump(name, size.0, size.1, &raster, &vector);
    let d = compare(&raster, &vector, size.0, size.1);
    println!("{name}: {outs:?} blurred max {:.1}, {:.4} % over {NOTICE}, ink {:.2} %, {:.2} % of pixels not identical", d.max_blurred, d.share * 100.0, d.ink * 100.0, d.raw_differ * 100.0);
    (d, outs)
}

fn assert_close(name: &str, d: &Diff) {
    assert!(d.max_blurred <= MAX_BLURRED, "{name}: blurred difference {:.1}", d.max_blurred);
    assert!(d.share <= MAX_SHARE, "{name}: {:.3} % of pixels differ noticeably", d.share * 100.0);
    assert!(d.ink <= MAX_INK, "{name}: ink differs by {:.2} %", d.ink * 100.0);
}

fn paper() -> Paper {
    // 200 pt pages at 300 dpi, 1:1 (no stretching): ~833 px square.
    Paper { dpi: (300.0, 300.0), size: (900, 900), offset: (30, 30), printable: (840, 840) }
}

fn strokes_pdf() -> Vec<u8> {
    let mut c = String::from("0 0 0.6 RG ");
    // Caps x joins, wide polylines.
    for (k, (cap, join)) in [(0, 0), (1, 1), (2, 2), (0, 1), (1, 2), (2, 0)].iter().enumerate() {
        let x = 15.0 + k as f64 * 30.0;
        c += &format!("{cap} J {join} j 6 w {x} 150 m {} 185 l {} 150 l S ", x + 10.0, x + 20.0);
    }
    // Miter limits on a sharp angle.
    c += "0 j 4 w 10 M 20 100 m 40 130 l 45 100 l S 1.5 M 70 100 m 90 130 l 95 100 l S ";
    // Dashes, with and without phase; round-cap dots.
    c += "0 J 2 w [6 3] 0 d 110 130 m 190 130 l S [6 3] 4 d 110 120 m 190 120 l S [1 2] 0 d 110 110 m 190 110 l S 1 J 3 w [0 6] 0 d 110 100 m 190 100 l S [] 0 d ";
    // Curves, thin and hairline strokes.
    c += "0 J 3 w 1 0 0 RG 20 20 m 60 90 100 -20 180 60 c S 0.5 w 20 40 m 190 45 l S 0 w 20 50 m 190 58 l S 0.2 w 20 70 m 190 75 l S";
    pdf(&c, 200, 200, "", &[])
}

fn fills_pdf() -> Vec<u8> {
    let star = |cx: f64, cy: f64, r: f64| {
        let mut s = String::new();
        for k in 0..5 {
            let a = std::f64::consts::FRAC_PI_2 + k as f64 * 4.0 * std::f64::consts::PI / 5.0;
            s += &format!("{:.3} {:.3} {} ", cx + r * a.cos(), cy + r * a.sin(), if k == 0 { "m" } else { "l" });
        }
        s + "h "
    };
    let circle = |cx: f64, cy: f64, r: f64| {
        let k = 0.5523 * r;
        format!(
            "{} {cy} m {} {} {} {} {cx} {} c {} {} {} {} {} {cy} c {} {} {} {} {cx} {} c {} {} {} {} {} {cy} c h ",
            cx + r, cx + r, cy + k, cx + k, cy + r, cy + r,
            cx - k, cy + r, cx - r, cy + k, cx - r,
            cx - r, cy - k, cx - k, cy - r, cy - r,
            cx + k, cy - r, cx + r, cy - k, cx + r
        )
    };
    let mut c = format!("0.1 0.5 0.1 rg {} f 0.6 0.1 0.1 rg {} f* ", star(50.0, 150.0, 40.0), star(150.0, 150.0, 40.0));
    // Nested clips: a rectangle, then a ring (even-odd), then fills.
    c += &format!("q 20 20 160 80 re W n {}{} W* n 0 0 0.7 rg 0 0 200 120 re f 1 0.8 0 rg 40 40 120 20 re f Q ", circle(100.0, 60.0, 50.0), circle(100.0, 60.0, 25.0));
    c += "0 g 10 5 0.4 10 re f 15 5 1.2 10 re f";
    pdf(&c, 200, 200, "", &[])
}

fn images_pdf() -> Vec<u8> {
    // An 8 x 6 RGB image (nearest-pixel sampling: no /Interpolate), placed
    // upright, rotated by 30 degrees, and a 1-bit stencil mask.
    let mut px = Vec::new();
    for y in 0..6u32 {
        for x in 0..8u32 {
            px.extend_from_slice(&[(x * 32) as u8, (y * 40) as u8, if (x + y) % 2 == 0 { 255 } else { 0 }]);
        }
    }
    let img = stream("/Type /XObject /Subtype /Image /Width 8 /Height 6 /ColorSpace /DeviceRGB /BitsPerComponent 8", &px);
    let mask_bits: Vec<u8> = (0..8).map(|y| if y % 2 == 0 { 0b1010_0101 } else { 0b0101_1010 }).collect();
    let mask = stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ImageMask true /BitsPerComponent 1", &mask_bits);
    let (s, c) = (30f64.to_radians().sin(), 30f64.to_radians().cos());
    let content = format!(
        "q 80 0 0 60 10 130 cm /Im0 Do Q q {:.4} {:.4} {:.4} {:.4} 120 100 cm /Im0 Do Q 0.8 0 0 rg q 60 0 0 60 20 20 cm /Im1 Do Q",
        70.0 * c,
        70.0 * s,
        -50.0 * s,
        50.0 * c
    );
    pdf(&content, 200, 200, "/XObject << /Im0 5 0 R /Im1 6 0 R >>", &[img, mask])
}

fn symbol_pdf() -> Vec<u8> {
    // Standard fonts that are not embedded: Symbol stays hayro's bundled
    // (CFF) font; Times may be the installed TrueType font or the bundled one.
    let c = "BT /F1 20 Tf 10 160 Td (abgdpqrs) Tj ET BT /F1 9 Tf 10 140 Td (ABGDEZHQIKLMNXOPRSTU) Tj ET \
        BT /F2 14 Tf 10 110 Td (Times text, 14 pt: Hamburgefonts) Tj ET BT /F2 7 Tf 10 95 Td (Small 7 pt text: the quick brown fox jumps over the lazy dog) Tj ET \
        BT /F2 30 Tf 0.2 0.2 0.6 rg 10 40 Td (Wy@&) Tj ET";
    pdf(c, 200, 200, "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Symbol >> /F2 << /Type /Font /Subtype /Type1 /BaseFont /Times-Roman >> >>", &[])
}

fn truetype_pdf() -> Option<Vec<u8>> {
    // The installed Arial embedded as a TrueType font program (FontFile2).
    let font = std::fs::read("C:\\Windows\\Fonts\\arial.ttf").ok()?;
    let widths: String = (32..127).map(|_| "556 ").collect();
    let fd = "<< /Type /FontDescriptor /FontName /ArialMT /Flags 32 /FontBBox [-665 -325 2000 1006] /ItalicAngle 0 /Ascent 905 /Descent -212 /CapHeight 716 /StemV 80 /FontFile2 6 0 R >>";
    let file = stream(&format!("/Length1 {}", font.len()), &font);
    let c = "BT /F1 18 Tf 10 170 Td (Embedded TrueType) Tj ET BT /F1 10 Tf 10 150 Td (The quick brown fox jumps) Tj ET \
        BT /F1 6 Tf 10 135 Td (Six point text over the line, 0123456789) Tj ET BT /F1 40 Tf 10 60 Td (Rag&) Tj ET";
    Some(pdf(
        c,
        200,
        200,
        &format!("/Font << /F1 << /Type /Font /Subtype /TrueType /BaseFont /ArialMT /FirstChar 32 /LastChar 126 /Widths [{widths}] /FontDescriptor 5 0 R >> >>"),
        &[fd.as_bytes().to_vec(), file],
    ))
}

fn transparency_pdf() -> Vec<u8> {
    let c = "0 g BT /F1 24 Tf 10 150 Td (Under glass) Tj ET /G0 gs 1 0 0 rg 20 130 80 50 re f /G1 gs 0 0 1 rg 120 20 60 60 re f \
        q 10 10 80 80 re W n /Sh0 sh Q";
    pdf(
        c,
        200,
        200,
        "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> /ExtGState << /G0 << /ca 0.4 >> /G1 << /ca 1 >> >> \
         /Shading << /Sh0 << /ShadingType 2 /ColorSpace /DeviceRGB /Coords [10 0 90 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 1 0] /C1 [0 0.5 0] /N 1 >> >> >>",
        &[],
    )
}

fn doc_of(bytes: Vec<u8>) -> Arc<pdfrust_scene::Document> {
    pdfrust_scene::Document::from_bytes(Arc::new(bytes)).unwrap()
}

/// Synthetic pages: every construct through both paths into memory DCs.
#[test]
fn print_vector_matches_raster_on_synthetic_pages() {
    let Some(gpu) = gpu() else { return };
    let mut r = Rasterizer::new(&gpu).unwrap();
    let mut cases: Vec<(&str, Vec<u8>)> = vec![("strokes", strokes_pdf()), ("fills-clips", fills_pdf()), ("images", images_pdf()), ("cff-standard-fonts", symbol_pdf())];
    if let Some(tt) = truetype_pdf() {
        cases.push(("embedded-truetype", tt));
    }
    for (name, bytes) in cases {
        let doc = doc_of(bytes);
        let (d, outs) = both(&mut r, name, &doc, 0, paper());
        // Vector, with at most the smallest print from the raster.
        assert!(matches!(outs[0], CellOutput::Vector { part: None | Some(Reason::SmallText), .. }), "{name}: printed as {outs:?}");
        assert_close(name, &d);
    }
}

/// A page with an opaque image too large for a draft (2600 x 2600 grey
/// pixels in 64-pixel blocks): the document keeps it in a deferred slot.
fn deferred_image_pdf() -> Vec<u8> {
    let n = 2600usize;
    let px: Vec<u8> = (0..n * n).map(|i| (((i % n) / 64 * 37 + (i / n) / 64 * 91) % 256) as u8).collect();
    let img = stream(&format!("/Type /XObject /Subtype /Image /Width {n} /Height {n} /ColorSpace /DeviceGray /BitsPerComponent 8"), &px);
    pdf("0 0 1 rg 10 10 30 30 re f q 120 0 0 120 60 60 cm /Im0 Do Q", 200, 200, "/XObject << /Im0 5 0 R >>", &[img])
}

/// A large image in a deferred slot prints as a vector image once the page
/// is complete (what printing loads), not as the whole page in pixels; a
/// draft (slot unfilled) prints it as a raster region, never as its grey
/// placeholder. Needs no GPU.
#[test]
fn print_vector_plans_deferred_images_as_images() {
    use super::color::ColorFix;
    use super::layout::place;
    use super::vector::{plan_page, Op};
    use pdfrust_core::PageSource;

    let doc = job::print_document(&doc_of(deferred_image_pdf()), Default::default());
    let draft = doc.load_page_draft(0).unwrap();
    assert!(draft.is_draft() && draft.stats().deferred_images == 1, "the image is deferred");
    let paper = Paper::simulated(80.0, 80.0, 300.0, 2.0);
    let p = place(doc.page_size(0), &paper, &Options { auto_rotate: false, ..Default::default() }).unwrap();

    let full = doc.load_page_list(0).unwrap();
    assert!(!full.is_draft());
    let plan = plan_page(&full, &p, &ColorFix::none());
    assert_eq!((plan.whole, plan.part), (None, None), "{:?}", plan.stats);
    assert!(plan.overlays.is_empty());
    let images: Vec<(u32, u32)> = plan.ops.iter().filter_map(|o| if let Op::Image { width, height, .. } = o { Some((*width, *height)) } else { None }).collect();
    assert_eq!(images.len(), 1, "{:?}", plan.stats);
    // The level of detail for the print resolution, not the source pixels.
    let (w, h) = images[0];
    assert!((100..2600).contains(&w) && (100..2600).contains(&h), "{w}x{h}");
    assert!(plan.ops.iter().any(|o| matches!(o, Op::Fill { rgb: [0, 0, 255], .. })));

    let plan = plan_page(&draft, &p, &ColorFix::none());
    assert_eq!(plan.whole, None);
    assert_eq!(plan.part, Some(Reason::Unsupported));
    assert_eq!(plan.overlays.len(), 1);
    assert!(!plan.ops.iter().any(|o| matches!(o, Op::Image { .. })));
    assert!(plan.ops.iter().all(|o| !matches!(o, Op::Fill { rgb, .. } if *rgb != [0, 0, 255])), "no placeholder fill");
}

/// The same page through both paths: vector output, the raster's sheet.
#[test]
fn print_vector_matches_raster_on_deferred_images() {
    let Some(gpu) = gpu() else { return };
    let mut r = Rasterizer::new(&gpu).unwrap();
    let doc = doc_of(deferred_image_pdf());
    let (d, outs) = both(&mut r, "deferred-image", &doc, 0, paper());
    assert!(matches!(outs[0], CellOutput::Vector { part: None, .. }), "printed as {outs:?}");
    assert_close("deferred-image", &d);
}

/// Transparency, a gradient: regions (or the page) fall back to the
/// raster, and the sheet is still the raster path's within the metric.
#[test]
fn print_vector_falls_back_for_transparency() {
    let Some(gpu) = gpu() else { return };
    let mut r = Rasterizer::new(&gpu).unwrap();
    let doc = doc_of(transparency_pdf());
    let (d, outs) = both(&mut r, "transparency", &doc, 0, paper());
    match outs[0] {
        CellOutput::Vector { overlays, part } => assert!(overlays >= 1 && part.is_some(), "{outs:?}"),
        CellOutput::Fallback(_) => {}
        CellOutput::Image => panic!("not vector output"),
    }
    assert_close("transparency", &d);
}

/// Real documents of the test set.
#[test]
fn print_vector_matches_raster_on_test_documents() {
    let Some(gpu) = gpu() else { return };
    let mut r = Rasterizer::new(&gpu).unwrap();
    let paper = Paper::simulated(110.0, 150.0, 200.0, 3.0);
    for (file, page) in [("text.pdf", 0), ("vectors.pdf", 0), ("transparency.pdf", 0), ("rotated.pdf", 0), ("patterns.pdf", 0)] {
        let doc = pdfrust_scene::Document::open(testdata(file)).unwrap();
        let (d, _) = both(&mut r, file, &doc, page, paper);
        assert_close(file, &d);
    }
    // Text at a printer's resolution, at its real size on A4 at 600 dpi:
    // vector outlines (the smallest print, if any, from the raster), still
    // the raster within the metric.
    let doc = pdfrust_scene::Document::open(testdata("text.pdf")).unwrap();
    let (d, outs) = both(&mut r, "text.pdf-600dpi", &doc, 0, Paper::simulated(210.0, 297.0, 600.0, 4.0));
    assert!(matches!(outs[0], CellOutput::Vector { .. }), "{outs:?}");
    assert_close("text.pdf at 600 dpi", &d);
}

/// Pure black and grayscale apply to vector colours as to the raster.
#[test]
fn print_vector_colour_options() {
    let Some(gpu) = gpu() else { return };
    let mut r = Rasterizer::new(&gpu).unwrap();
    let doc = doc_of(pdf("0 0 0 1 k 0 0 100 100 re f 1 0 0 rg 100 0 100 100 re f", 200, 100, "", &[]));
    let paper = Paper { dpi: (72.0, 72.0), size: (200, 100), offset: (0, 0), printable: (200, 100) };
    let px = |s: &[u8], x: usize, y: usize| [s[(y * 200 + x) * 4], s[(y * 200 + x) * 4 + 1], s[(y * 200 + x) * 4 + 2]];
    let o = Options { auto_rotate: false, ..Default::default() };
    for opts in [o, Options { grayscale: true, ..o }, Options { pure_black: false, ..o }] {
        let (a, _, _) = sheet(&mut r, &doc, 0, paper, Output::Image, opts);
        let (b, _, outs) = sheet(&mut r, &doc, 0, paper, Output::Automatic, opts);
        assert!(matches!(outs[0], CellOutput::Vector { .. }));
        assert_eq!(px(&a, 50, 50), px(&b, 50, 50), "{opts:?}");
        assert_eq!(px(&a, 150, 50), px(&b, 150, 50), "{opts:?}");
    }
}

mod print_to_pdf {
    //! What "Microsoft Print to PDF" makes of vector output: searchable?
    //! how large? Run by hand (it prints, to a file only):
    //! `cargo test -p pdfrust-app print_to_pdf -- --ignored --nocapture`.

    use super::super::device::Target;
    use super::super::gdi::experiment::{glyph_index_text, printers, unicode_text, PRINT_TO_PDF};
    use super::super::win::Printer;
    use super::*;

    fn words(t: &str) -> Vec<String> {
        t.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 4).map(|w| w.to_lowercase()).collect()
    }

    /// Print one page drawn by `draw` to `out`.
    fn raw_job(out: &std::path::Path, draw: impl FnOnce(isize) -> Result<(), String>) -> Result<(), String> {
        let mut p = Printer::open(PRINT_TO_PDF).map_err(|e| format!("{e:?}"))?;
        p.start_doc("pdfrust vector experiment", Some(out)).map_err(|e| format!("{e:?}"))?;
        p.begin_page().map_err(|e| format!("{e:?}"))?;
        let hdc = p.gdi().unwrap();
        let r = draw(hdc);
        p.end_page().map_err(|e| format!("{e:?}"))?;
        p.end_doc().map_err(|e| format!("{e:?}"))?;
        r
    }

    fn job_to(r: &mut Rasterizer, doc: &Arc<pdfrust_scene::Document>, pages: Vec<usize>, output: Output, out: &std::path::Path) -> Result<Vec<CellOutput>, String> {
        let mut p = Printer::open(PRINT_TO_PDF).map_err(|e| format!("{e:?}"))?;
        let spec = JobSpec::new(job::print_document(doc, Default::default()), pages, Options { output, ..Default::default() });
        p.start_doc("pdfrust vector experiment", Some(out)).map_err(|e| format!("{e:?}"))?;
        let mut outs = Vec::new();
        job::run(&spec, &mut p, r, &AtomicBool::new(false), &mut |_, _| {}, &mut |rep| outs.push(rep.output)).map_err(|e| format!("{e:?}"))?;
        p.end_doc().map_err(|e| format!("{e:?}"))?;
        Ok(outs)
    }

    fn text_of(path: &std::path::Path, pages: usize) -> String {
        use pdfrust_core::PageSource;
        match pdfrust_scene::Document::open(path) {
            Ok(d) => (0..pages.min(d.page_count())).filter_map(|i| d.page_text(i).ok()).map(|t| t.text()).collect::<Vec<_>>().join("\n"),
            Err(e) => format!("<unreadable: {e}>"),
        }
    }

    /// The share of the source's words found in the output's text.
    fn found(src: &str, out: &str) -> (usize, usize) {
        let have: std::collections::HashSet<String> = words(out).into_iter().collect();
        let want = words(src);
        (want.iter().filter(|w| have.contains(*w)).count(), want.len())
    }

    #[test]
    #[ignore]
    fn print_to_pdf_experiment() {
        if !printers().iter().any(|n| n == PRINT_TO_PDF) {
            eprintln!("skipped: no \"{PRINT_TO_PDF}\" printer");
            return;
        }
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfrust-vector-print-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let size = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let mut report = Vec::new();

        // (1) Unicode text in an installed font.
        let a = dir.join("unicode.pdf");
        let ra = raw_job(&a, |hdc| unicode_text(hdc, "Searchable Unicode words: kvadrat žućkasti", (300.0, 300.0), 80.0));
        report.push(format!("unicode ExtTextOutW: {ra:?}, {} bytes, text {:?}", size(&a), text_of(&a, 1)));

        // (2) Glyph-index text in a privately registered TrueType font.
        let b = dir.join("glyph-index.pdf");
        let arial = std::fs::read("C:\\Windows\\Fonts\\arial.ttf").unwrap_or_default();
        let rb = raw_job(&b, |hdc| glyph_index_text(hdc, &arial, "Arial", "GlyphIndex words: kvadrat", (300, 600), 80));
        report.push(format!("glyph-index ExtTextOutW: {rb:?}, {} bytes, text {:?}", size(&b), text_of(&b, 1)));

        // (3) Whole jobs, both outputs.
        if let Some(gpu) = gpu() {
            let mut r = Rasterizer::new(&gpu).unwrap();
            let mut docs: Vec<(String, Arc<pdfrust_scene::Document>, Vec<usize>)> = Vec::new();
            for f in ["text.pdf", "long.pdf"] {
                if let Ok(d) = pdfrust_scene::Document::open(testdata(f)) {
                    use pdfrust_core::PageSource;
                    let n = d.page_count().min(3);
                    docs.push((f.into(), d, (0..n).collect()));
                }
            }
            // A real print file of your own, if any (skipped when unset).
            if let Some(real) = std::env::var_os("PDFRUST_COMPARE_PDF").map(PathBuf::from) {
                if let Ok(d) = pdfrust_scene::Document::open(&real) {
                    use pdfrust_core::PageSource;
                    let n = d.page_count().min(3);
                    let name = real.file_name().map_or_else(|| "compare.pdf".into(), |n| n.to_string_lossy().into_owned());
                    docs.push((name, d, (0..n).collect()));
                }
            }
            for (name, d, pages) in &docs {
                let src: String = pages.iter().filter_map(|&i| d.page_text(i).ok()).map(|t| t.text()).collect::<Vec<_>>().join("\n");
                let (vi, ve) = (dir.join(format!("{name}-image.pdf")), dir.join(format!("{name}-vector.pdf")));
                let t0 = std::time::Instant::now();
                let oi = job_to(&mut r, d, pages.clone(), Output::Image, &vi);
                let ti = t0.elapsed();
                let t1 = std::time::Instant::now();
                let ov = job_to(&mut r, d, pages.clone(), Output::Automatic, &ve);
                let tv = t1.elapsed();
                let (fi, n) = found(&src, &text_of(&vi, pages.len()));
                let (fv, _) = found(&src, &text_of(&ve, pages.len()));
                report.push(format!(
                    "{name} ({} pages): image {} bytes in {:.1} s ({oi:?}), words found {fi}/{n}; vector {} bytes in {:.1} s ({ov:?}), words found {fv}/{n}",
                    pages.len(),
                    size(&vi),
                    ti.as_secs_f64(),
                    size(&ve),
                    tv.as_secs_f64()
                ));
                // The two PDFs look alike (the text layer is invisible):
                // render their first pages and compare.
                if let (Ok(di), Ok(dv)) = (pdfrust_scene::Document::open(&vi), pdfrust_scene::Document::open(&ve)) {
                    let paper = Paper::simulated(210.0, 297.0, 100.0, 0.0);
                    let o = Options { auto_rotate: false, pure_black: false, ..Default::default() };
                    let (si, sz, _) = sheet(&mut r, &di, 0, paper, Output::Image, o);
                    let (sv, _, _) = sheet(&mut r, &dv, 0, paper, Output::Image, o);
                    dump(&format!("p2pdf-{name}"), sz.0, sz.1, &si, &sv);
                    let diff = compare(&si, &sv, sz.0, sz.1);
                    report.push(format!("{name}: the two PDFs rendered at 100 dpi: {diff:?}"));
                }
            }
        }
        for l in &report {
            println!("{l}");
        }
        // Nothing stays behind.
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!dir.exists());
    }
}
