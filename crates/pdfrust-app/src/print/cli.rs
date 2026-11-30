//! `pdfrust FILE.pdf --print-test DIR [options]`: the whole print pipeline
//! (page selection, loading, placement, banded rasterization) without the
//! GDI device, into simulated sheets written as `DIR/sheet-NNN.png` (the
//! sheet at device resolution, the unprintable margin grey). With
//! `--print-to PRINTER --print-output FILE` the same job goes to a real
//! printer driver without any dialog, which writes the job to FILE (for
//! "Microsoft Print to PDF").

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use pdfrust_core::PageSource;

use super::device::{MemoryTarget, Target};
use super::job::{self, JobSpec, SheetReport};
use super::layout::{Layout, Options, Order, Output, PageSet, Paper, Quality, Scaling, Sides};
use super::raster::{Banding, Rasterizer};
use super::{range, PrintError};

pub const USAGE: &str = "\
usage: pdfrust FILE.pdf --print-test DIR [options]
       pdfrust FILE.pdf --print-to PRINTER --print-output OUT [options]

  --print-test DIR        print into simulated sheets DIR/sheet-NNN.png
  --print-to PRINTER      print to that printer with its default settings,
  --print-output OUT      written by the driver to OUT (no dialog)
  --pages SPEC            all (default), current, or e.g. \"1-3, 7\"
  --page N                the current page for --pages current (1-based)
  --paper a4|a3|a5|letter|legal|a0|WxH   simulated sheet (default a4; WxH
                          in millimetres)
  --landscape             simulated sheet turned
  --dpi N                 simulated printer resolution (default 300)
  --margin MM             simulated unprintable margin (default 5)
  --scale fit|actual|shrink|PERCENT   page size (default fit)
  --odd | --even  --reverse   page set
  --nup N [--order across|across-rtl|down|down-rtl] [--borders]
                          N (2, 4, 6, 9, 16) pages per sheet
  --booklet [front|back]  booklet (both sides, or one side only)
  --poster PERCENT [--overlap MM]   poster over several sheets
  --grayscale  --no-pure-black  --high-quality
  --vector                Output: Automatic (vector where exact, images
                          for transparency etc.; simulated sheets are
                          drawn with GDI on Windows)
  --duplex                simulated duplex (copies keep sheets together)
  --switch-orientation    simulated driver that turns the paper per page
  --no-rotate             do not turn pages to the paper's orientation
  --no-centre             top-left of the printable area instead of centred
  --copies N  --uncollated
  --band-rows N  --strip N    banding: rows per band / per render (default:
                          one band per page up to 128 MB, else 64 MB bands;
                          strips of ~1.3 Mpx)
";

struct Cli {
    file: PathBuf,
    out_dir: Option<PathBuf>,
    printer: Option<String>,
    output: Option<PathBuf>,
    pages: String,
    page: usize,
    paper: (f64, f64),
    landscape: bool,
    dpi: f64,
    margin: f64,
    options: Options,
    copies: u32,
    collate: bool,
    band_rows: Option<u32>,
    strip: Option<u32>,
    duplex: bool,
    switch_orientation: bool,
}

/// Run the print automation if the command line asks for it.
pub fn run_if_requested(args: &[String]) -> Option<i32> {
    if !args.iter().any(|a| a == "--print-test" || a == "--print-to") {
        return None;
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return Some(0);
    }
    crate::startup::init(false);
    let cli = match parse(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return Some(64);
        }
    };
    Some(match run(&cli) {
        Ok(()) => 0,
        Err(PrintError::Cancelled) => {
            eprintln!("error: cancelled");
            1
        }
        Err(PrintError::Failed(m)) => {
            eprintln!("error: {m}");
            1
        }
    })
}

fn parse(args: &[String]) -> Result<Cli, String> {
    let mut c = Cli {
        file: PathBuf::new(),
        out_dir: None,
        printer: None,
        output: None,
        pages: "all".into(),
        page: 1,
        paper: Paper::named("a4").unwrap(),
        landscape: false,
        dpi: 300.0,
        margin: 5.0,
        options: Options::default(),
        copies: 1,
        collate: true,
        band_rows: None,
        strip: None,
        duplex: false,
        switch_orientation: false,
    };
    let mut file = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| format!("{a} needs a value"));
        let num = |v: String| v.parse::<f64>().ok().filter(|x| x.is_finite() && *x > 0.0).ok_or_else(|| format!("bad value {v:?}"));
        match a.as_str() {
            "--print-test" => c.out_dir = Some(val()?.into()),
            "--print-to" => c.printer = Some(val()?),
            "--print-output" => c.output = Some(val()?.into()),
            "--pages" => c.pages = val()?,
            "--page" => c.page = num(val()?)? as usize,
            "--paper" => {
                let v = val()?;
                // A name, or WIDTHxHEIGHT in millimetres.
                let custom = v.split_once(['x', 'X']).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                c.paper = Paper::named(&v).or(custom).ok_or_else(|| format!("unknown paper {v:?}"))?;
            }
            "--landscape" => c.landscape = true,
            "--dpi" => c.dpi = num(val()?)?,
            "--margin" => c.margin = val()?.parse().map_err(|_| "bad --margin".to_string())?,
            "--scale" => {
                c.options.scaling = match val()?.as_str() {
                    "fit" => Scaling::Fit,
                    "actual" => Scaling::Actual,
                    "shrink" => Scaling::Shrink,
                    v => Scaling::Custom(v.trim_end_matches('%').parse::<u16>().map_err(|_| format!("unknown scaling {v:?}"))?),
                }
            }
            "--odd" => c.options.page_set = PageSet::Odd,
            "--even" => c.options.page_set = PageSet::Even,
            "--reverse" => c.options.reverse = true,
            "--nup" => {
                let n = num(val()?)? as u8;
                c.options.layout = Layout::NUp { per_sheet: n, order: Order::Horizontal, borders: false };
            }
            "--order" => {
                let o = match val()?.as_str() {
                    "across" => Order::Horizontal,
                    "across-rtl" => Order::HorizontalReversed,
                    "down" => Order::Vertical,
                    "down-rtl" => Order::VerticalReversed,
                    v => return Err(format!("unknown order {v:?}")),
                };
                if let Layout::NUp { order, .. } = &mut c.options.layout {
                    *order = o;
                }
            }
            "--borders" => {
                if let Layout::NUp { borders, .. } = &mut c.options.layout {
                    *borders = true;
                }
            }
            "--booklet" => c.options.layout = Layout::Booklet { sides: Sides::Both },
            "front" | "back" if matches!(c.options.layout, Layout::Booklet { .. }) => {
                c.options.layout = Layout::Booklet { sides: if a == "front" { Sides::Front } else { Sides::Back } };
            }
            "--poster" => c.options.layout = Layout::Poster { scale: num(val()?)? as u16, overlap_mm: 10.0, marks: false },
            "--overlap" => {
                let v: f64 = val()?.parse().map_err(|_| "bad --overlap".to_string())?;
                if let Layout::Poster { overlap_mm, .. } = &mut c.options.layout {
                    *overlap_mm = v;
                }
            }
            "--grayscale" => c.options.grayscale = true,
            "--no-pure-black" => c.options.pure_black = false,
            "--high-quality" => c.options.quality = Quality::High,
            "--vector" => c.options.output = Output::Automatic,
            "--duplex" => c.duplex = true,
            "--switch-orientation" => c.switch_orientation = true,
            "--no-rotate" => c.options.auto_rotate = false,
            "--no-centre" | "--no-center" => c.options.centre = false,
            "--copies" => c.copies = num(val()?)? as u32,
            "--uncollated" => c.collate = false,
            "--band-rows" => c.band_rows = Some(num(val()?)? as u32),
            "--strip" => c.strip = Some(num(val()?)? as u32),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s => {
                if file.replace(PathBuf::from(s)).is_some() {
                    return Err(format!("unexpected argument {s}"));
                }
            }
        }
    }
    c.file = file.ok_or("a document is needed")?;
    if c.printer.is_some() != c.output.is_some() {
        return Err("--print-to and --print-output go together".into());
    }
    if c.printer.is_some() == c.out_dir.is_some() {
        return Err("use either --print-test or --print-to".into());
    }
    Ok(c)
}

fn run(c: &Cli) -> Result<(), PrintError> {
    let fail = |e: &dyn std::fmt::Display| PrintError::Failed(e.to_string());
    let doc = pdfrust_scene::Document::open(&c.file).map_err(|e| fail(&e))?;
    let count = doc.page_count();
    let pages = range::parse(&c.pages, count, c.page.saturating_sub(1)).and_then(|s| s.pages(count)).map_err(|e| fail(&e))?;
    let banding = match (c.band_rows, c.strip) {
        (None, None) => None,
        (r, ch) => Some(Banding { rows: r.unwrap_or(1024), strip: ch.unwrap_or(256) }),
    };
    let mut spec = JobSpec::new(job::print_document(&doc, c.options.annots), pages, c.options);
    spec.copies = c.copies;
    spec.collate = c.collate;
    spec.banding = banding;
    spec.duplex = c.duplex;
    let t0 = Instant::now();
    let gpu = pdfrust_render::Gpu::headless().map_err(|e| fail(&e))?;
    let mut raster = Rasterizer::new(&gpu)?;
    println!("gpu + renderer: {:.0} ms", t0.elapsed().as_secs_f64() * 1e3);
    let cancel = AtomicBool::new(false);
    let t1 = Instant::now();
    let mut report = |r: &SheetReport| match &r.placement {
        Some(p) => println!(
            "page {}: {:?} {} scale {:.4} page {}x{} at {},{} dest {}x{} raster {}x{}  {} bands {} renders  load {:.0} ms encode {:.0} ms gpu+readback {:.0} ms sheet {:.0} ms",
            r.page + 1,
            r.output,
            if p.rotated { "rotated" } else { "upright" },
            p.scale,
            p.page.w(),
            p.page.h(),
            p.page.x0,
            p.page.y0,
            p.dest.w(),
            p.dest.h(),
            p.raster.0,
            p.raster.1,
            r.raster.bands,
            r.raster.renders,
            r.load.as_secs_f64() * 1e3,
            r.raster.encode.as_secs_f64() * 1e3,
            r.raster.gpu.as_secs_f64() * 1e3,
            r.total.as_secs_f64() * 1e3
        ),
        None => println!("page {}: outside the printable area (blank sheet)", r.page + 1),
    };
    let sheets = match (&c.out_dir, &c.printer) {
        (Some(dir), _) => {
            std::fs::create_dir_all(dir).map_err(|e| fail(&e))?;
            let (w, h) = if c.landscape { (c.paper.1, c.paper.0) } else { c.paper };
            let mut target = MemoryTarget::new(Paper::simulated(w, h, c.dpi, c.margin));
            target.dir = Some(dir.clone());
            target.switch_orientation = c.switch_orientation;
            target.gdi = c.options.output == Output::Automatic;
            print_paper(&target.paper());
            job::run(&spec, &mut target, &mut raster, &cancel, &mut |_, _| {}, &mut report)?
        }
        #[cfg(windows)]
        (None, Some(name)) => {
            let mut printer = super::win::Printer::open(name)?;
            if c.options.grayscale {
                printer.monochrome();
            }
            print_paper(&printer.paper());
            let output = c.output.as_ref().unwrap();
            let title = c.file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            printer.start_doc(&title, Some(output))?;
            let n = job::run(&spec, &mut printer, &mut raster, &cancel, &mut |_, _| {}, &mut report)?;
            printer.end_doc()?;
            println!("written by the driver: {}", output.display());
            n
        }
        _ => return Err(PrintError::Failed(crate::l10n::Text::get(super::text::T::ErrUnsupported).into())),
    };
    println!("printed {sheets} sheet(s) in {:.0} ms", t1.elapsed().as_secs_f64() * 1e3);
    Ok(())
}

fn print_paper(p: &Paper) {
    println!(
        "paper: {}x{} px at {:.0}x{:.0} dpi, printable {}x{} at {},{}",
        p.size.0, p.size.1, p.dpi.0, p.dpi.1, p.printable.0, p.printable.1, p.offset.0, p.offset.1
    );
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pdfrust_core::kurbo::Size;

    use super::super::layout::{place, Placement};
    use super::super::raster::Band;
    use super::*;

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

    /// The raster of a page under `banding`, assembled from its bands.
    fn raster_of(r: &mut Rasterizer, doc: &pdfrust_scene::Document, page: usize, p: &Placement, banding: Banding) -> (Vec<u8>, u32) {
        let list = doc.load_page_list(page).unwrap();
        let (w, h) = p.raster;
        let mut out = vec![0u8; w as usize * h as usize * 4];
        let mut next = 0;
        let st = r
            .page(&list, p, banding, false, &|| false, &mut |b: &Band| {
                assert_eq!(b.y0, next, "bands follow each other without gaps");
                assert_eq!(b.width, w);
                for y in 0..b.rows {
                    for x in 0..w {
                        let at = ((b.y0 + y) as usize * w as usize + x as usize) * 4;
                        out[at..at + 3].copy_from_slice(&b.rgb(x, y));
                        out[at + 3] = 255;
                    }
                }
                next = b.y0 + b.rows;
                Ok(())
            })
            .unwrap();
        assert_eq!(next, h, "the bands cover the page");
        (out, st.bands)
    }

    /// Bands and strips join without seams (no gaps, no overlaps): a page
    /// rendered in many small bands and strips equals, within one level,
    /// the same page rendered in one piece.
    #[test]
    fn banded_raster_matches_one_piece() {
        let Some(gpu) = gpu() else { return };
        let mut r = Rasterizer::new(&gpu).unwrap();
        for (file, page, rotate) in [("text.pdf", 0, false), ("vectors.pdf", 0, false), ("rotated.pdf", 0, true), ("transparency.pdf", 0, false), ("images.pdf", 1, false)] {
            let doc = pdfrust_scene::Document::open(testdata(file)).unwrap();
            // A small sheet keeps the one-piece render within one Vello render.
            let paper = Paper::simulated(100.0, 140.0, 150.0, 4.0);
            let opts = Options { auto_rotate: rotate, ..Default::default() };
            let p = place(doc.page_size(page), &paper, &opts).unwrap();
            let (w, h) = p.raster;
            let (one, bands) = raster_of(&mut r, &doc, page, &p, Banding { rows: h, strip: h });
            assert_eq!(bands, 1);
            for banding in [Banding { rows: 37, strip: 37 }, Banding { rows: 100, strip: 13 }] {
                let (banded, bands) = raster_of(&mut r, &doc, page, &p, banding);
                assert!(bands >= 3);
                let mut worst = 0u8;
                let mut differ = 0usize;
                for (a, b) in one.iter().zip(&banded) {
                    let d = a.abs_diff(*b);
                    worst = worst.max(d);
                    differ += (d > 0) as usize;
                }
                println!("{file}: {w}x{h} one piece vs {banding:?} ({bands} bands): max difference {worst}, {differ} values differ");
                assert!(worst <= 1, "{file}: seams between bands or strips (max difference {worst})");
            }
            assert!(one.chunks_exact(4).any(|px| px[0] < 128), "{file}: the page is empty");
        }
    }

    /// Why strips span the whole width: shifting the target sideways
    /// changes how text is rendered (glyph stems by up to ~20 levels), while
    /// shifting it vertically changes nothing. A plain Vello scene does not
    /// show this; the same holds for the view's tiles. Printed with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn horizontal_offset_changes_text_rendering() {
        let Some(gpu) = gpu() else { return };
        let mut r = Rasterizer::new(&gpu).unwrap();
        let doc = pdfrust_scene::Document::open(testdata("text.pdf")).unwrap();
        let paper = Paper::simulated(100.0, 140.0, 150.0, 4.0);
        let p = place(doc.page_size(0), &paper, &Options::default()).unwrap();
        let (w, h) = p.raster;
        let (one, _) = raster_of(&mut r, &doc, 0, &p, Banding { rows: h, strip: h });
        for (dx, dy) in [(0u32, 37u32), (0, 256), (1, 0), (16, 0), (100, 0), (256, 0)] {
            let mut q = p;
            q.page_to_raster = pdfrust_core::kurbo::Affine::translate((-(dx as f64), -(dy as f64))) * p.page_to_raster;
            q.raster = (w - dx, h - dy);
            let (sh, _) = raster_of(&mut r, &doc, 0, &q, Banding { rows: h, strip: h });
            let (mut worst, mut n) = (0, 0);
            for y in 0..(h - dy) {
                for x in 0..(w - dx) {
                    for c in 0..3 {
                        let a = one[(((y + dy) * w + x + dx) * 4 + c) as usize];
                        let b = sh[((y * (w - dx) + x) * 4 + c) as usize];
                        worst = worst.max(a.abs_diff(b));
                        n += (a.abs_diff(b) > 1) as usize;
                    }
                }
            }
            println!("target shifted by {dx},{dy}: max difference {worst}, {n} values differ by more than 1");
        }
    }

    /// The whole job on simulated sheets: placement, orientation, copies.
    #[test]
    fn job_prints_sheets_in_order_with_orientation() {
        let Some(gpu) = gpu() else { return };
        let mut r = Rasterizer::new(&gpu).unwrap();
        let doc = pdfrust_scene::Document::open(testdata("rotated.pdf")).unwrap();
        let n = doc.page_count();
        assert!(n >= 2);
        let paper = Paper::simulated(105.0, 148.0, 72.0, 5.0);
        let mut target = MemoryTarget::new(paper);
        target.keep = true;
        let pages = range::parse("2,1", n, 0).unwrap().pages(n).unwrap();
        let mut spec = JobSpec::new(doc.clone(), pages, Options::default());
        spec.copies = 2;
        spec.collate = false;
        spec.banding = Some(Banding { rows: 40, strip: 9 });
        assert_eq!(spec.sheets(&paper), vec![vec![1], vec![1], vec![0], vec![0]]);
        let mut seen = Vec::new();
        let cancel = AtomicBool::new(false);
        let sheets = job::run(&spec, &mut target, &mut r, &cancel, &mut |_, _| {}, &mut |rep| seen.push((rep.page, rep.placement))).unwrap();
        assert_eq!(sheets, 4);
        assert_eq!(target.sheets.len(), 4);
        assert_eq!(target.sheets[0], target.sheets[1], "copies are identical");
        for (page, placement) in &seen {
            let size = doc.page_size(*page);
            let p = placement.expect("on the sheet");
            let landscape = size.width > size.height;
            assert_eq!(p.rotated, landscape, "page {page} ({size:?}) on portrait paper");
            // The printed area is inside the printable area and has ink.
            assert!(p.dest.x0 >= 0 && p.dest.y0 >= 0 && p.dest.x1 <= paper.printable.0 && p.dest.y1 <= paper.printable.1);
        }
        // Margins stay unprinted; the page area is drawn.
        let (w, _) = target.size();
        let sheet = &target.sheets[2];
        let px = |x: usize, y: usize| &sheet[(y * w as usize + x) * 4..(y * w as usize + x) * 4 + 3];
        assert_eq!(px(0, 0), &[226, 226, 226]);
        // Collated copies: 1 2 1 2.
        let spec = JobSpec { collate: true, ..spec };
        assert_eq!(spec.sheets(&paper), vec![vec![1], vec![0], vec![1], vec![0]]);
        // Cancelling stops before the next sheet.
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut t2 = MemoryTarget::new(paper);
        assert_eq!(job::run(&spec, &mut t2, &mut r, &cancel, &mut |_, _| {}, &mut |_| {}), Err(PrintError::Cancelled));
        let _ = Arc::strong_count(&doc);
    }

    /// The simulated sheet shows the page where the placement says: a page
    /// that is black all over, fitted and centred.
    #[test]
    fn sheet_shows_the_page_where_placed() {
        let Some(gpu) = gpu() else { return };
        let mut r = Rasterizer::new(&gpu).unwrap();
        // A landscape page filled black.
        let pdf = one_page_pdf("0 0 0 rg 0 0 400 200 re f", 400, 200);
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(pdf)).unwrap();
        let paper = Paper::simulated(100.0, 150.0, 100.0, 5.0);
        let mut target = MemoryTarget::new(paper);
        target.keep = true;
        let mut spec = JobSpec::new(doc.clone(), vec![0], Options { pure_black: false, ..Default::default() });
        spec.banding = Some(Banding { rows: 33, strip: 7 });
        job::run(&spec, &mut target, &mut r, &AtomicBool::new(false), &mut |_, _| {}, &mut |_| {}).unwrap();
        let p = place(Size::new(400.0, 200.0), &paper, &Options::default()).unwrap();
        assert!(p.rotated);
        let (w, h) = target.size();
        let sheet = &target.sheets[0];
        let mut black = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                if sheet[((y * w as i32 + x) * 4) as usize] < 128 {
                    black = (black.0.min(x), black.1.min(y), black.2.max(x + 1), black.3.max(y + 1));
                }
            }
        }
        let (ox, oy) = paper.offset;
        assert_eq!(black, (p.page.x0 + ox, p.page.y0 + oy, p.page.x1 + ox, p.page.y1 + oy), "the black page fills its placement exactly");
        // Centred on the sheet.
        assert!((black.0 - (w as i32 - black.2)).abs() <= 1 && (black.1 - (h as i32 - black.3)).abs() <= 1);
    }

    fn one_page_pdf(content: &str, w: u32, h: u32) -> Vec<u8> {
        super::super::raster::one_page_pdf(content, w, h)
    }

    /// 100 % K prints as RGB black, its edges as neutral greys; grayscale
    /// leaves no colour; a red stays red without it.
    #[test]
    fn black_ink_prints_as_pure_black() {
        let Some(gpu) = gpu() else { return };
        let mut r = Rasterizer::new(&gpu).unwrap();
        let pdf = one_page_pdf("0 0 0 1 k 0 0 100 100 re f 1 0 0 rg 100 0 100 100 re f", 200, 100);
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(pdf)).unwrap();
        let paper = Paper { dpi: (72.0, 72.0), size: (200, 100), offset: (0, 0), printable: (200, 100) };
        let sheet = |r: &mut Rasterizer, o: Options| {
            let mut t = MemoryTarget::new(paper);
            t.keep = true;
            let spec = JobSpec::new(doc.clone(), vec![0], Options { auto_rotate: false, ..o });
            job::run(&spec, &mut t, r, &AtomicBool::new(false), &mut |_, _| {}, &mut |_| {}).unwrap();
            t.sheets.remove(0)
        };
        let px = |s: &[u8], x: usize, y: usize| [s[(y * 200 + x) * 4], s[(y * 200 + x) * 4 + 1], s[(y * 200 + x) * 4 + 2]];
        let plain = sheet(&mut r, Options { pure_black: false, ..Default::default() });
        let k = px(&plain, 50, 50);
        assert!(k[0] > 0 && k != [k[0]; 3], "100 % K renders as a tinted dark grey: {k:?}");
        let fixed = sheet(&mut r, Options::default());
        assert_eq!(px(&fixed, 50, 50), [0, 0, 0]);
        assert_eq!(px(&fixed, 150, 50), px(&plain, 150, 50), "colours stay");
        let grey = sheet(&mut r, Options { grayscale: true, ..Default::default() });
        let red = px(&grey, 150, 50);
        assert!(red[0] == red[1] && red[1] == red[2] && red[0] < 255);
        assert_eq!(px(&grey, 50, 50), [0, 0, 0]);
    }

    /// N-up, booklet and poster jobs on simulated sheets.
    #[test]
    fn imposed_jobs_print_the_planned_sides() {
        let Some(gpu) = gpu() else { return };
        let mut r = Rasterizer::new(&gpu).unwrap();
        let pdf = one_page_pdf("0 g 0 0 400 600 re f", 400, 600);
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(pdf)).unwrap();
        let paper = Paper::simulated(105.0, 148.0, 50.0, 4.0);
        let run = |r: &mut Rasterizer, layout: Layout, pages: Vec<usize>| {
            let mut t = MemoryTarget::new(paper);
            t.keep = true;
            let spec = JobSpec::new(doc.clone(), pages, Options { layout, ..Default::default() });
            let n = job::run(&spec, &mut t, r, &AtomicBool::new(false), &mut |_, _| {}, &mut |_| {}).unwrap();
            (n, t.sheets)
        };
        let ink = |s: &[u8]| s.chunks_exact(4).filter(|p| p[0] < 60).count();
        let (n, sheets) = run(&mut r, Layout::NUp { per_sheet: 4, order: Order::Horizontal, borders: true }, vec![0; 6]);
        assert_eq!((n, sheets.len()), (2, 2));
        assert!(ink(&sheets[0]) > ink(&sheets[1]) * 3 / 2, "4 pages then 2");
        let (n, _) = run(&mut r, Layout::Booklet { sides: Sides::Both }, vec![0; 5]);
        assert_eq!(n, 4, "5 pages: 2 sheets, 4 sides");
        let (n, sheets) = run(&mut r, Layout::Poster { scale: 200, overlap_mm: 5.0, marks: false }, vec![0]);
        assert!(n >= 4 && sheets.iter().all(|s| ink(s) > 0), "{n} tiles");
        // A driver that turns the paper: a landscape page is printed
        // upright on a landscape sheet.
        let land = pdfrust_scene::Document::from_bytes(Arc::new(one_page_pdf("0 g 0 0 10 10 re f", 600, 400))).unwrap();
        let mut t = MemoryTarget::new(paper);
        t.keep = true;
        t.switch_orientation = true;
        let mut seen = Vec::new();
        let spec = JobSpec::new(land, vec![0], Options::default());
        job::run(&spec, &mut t, &mut r, &AtomicBool::new(false), &mut |_, _| {}, &mut |rep| seen.push(rep.placement.unwrap())).unwrap();
        assert!(t.sizes[0].0 > t.sizes[0].1, "landscape sheet");
        assert!(!seen[0].rotated);
    }
}
