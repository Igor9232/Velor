//! Export formats on the command line (see `pdfrust-edit`):
//!
//! ```text
//! pdfrust-cli pages-to-images <pdf> [--format png|jpeg|tiff] [--quality 85] [--color color|gray|mono] [--threshold 128]
//!                             [--compression none|packbits|deflate|g4] [--dpi 150] [--pages ..] [--multipage] -o "out-{page}.jpg"
//! pdfrust-cli export-svg      <pdf> [--dpi 150] [--pages ..] -o "out-{page}.svg"
//! pdfrust-cli export-markdown <pdf> [--pages ..] -o out.md
//! pdfrust-cli export-html     <pdf> [--pages ..] -o out.html
//! pdfrust-cli export-docx     <pdf> [--pages ..] -o out.docx
//! pdfrust-cli export-csv      <pdf> [--pages ..] [--area "page,x0,y0,x1,y1"] [--delimiter comma|semicolon|tab] -o out.csv
//! pdfrust-cli encode-jpeg     <png> [--quality 85] [--444] -o out.jpg
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use pdfrust_edit::*;

pub const USAGE: &str = "  pdfrust-cli pages-to-images <pdf> [--format png|jpeg|tiff] [--quality 85] [--color color|gray|mono] [--threshold 128]
                              [--compression none|packbits|deflate|g4] [--dpi 150] [--pages ..] [--multipage] -o \"out-{page}.jpg\"
                              (--multipage: all pages into one TIFF file -o out.tif)
  pdfrust-cli export-svg      <pdf> [--dpi 150 (parts SVG cannot show)] [--pages ..] -o \"out-{page}.svg\"
  pdfrust-cli export-markdown <pdf> [--pages ..] -o out.md
  pdfrust-cli export-html     <pdf> [--pages ..] -o out.html
  pdfrust-cli export-docx     <pdf> [--pages ..] -o out.docx   (text and structure, not the layout)
  pdfrust-cli export-csv      <pdf> [--pages ..] [--area \"page,x0,y0,x1,y1\" (points from the top left)] [--delimiter comma|semicolon|tab] -o out.csv
  pdfrust-cli encode-jpeg     <png> [--quality 85] [--444] -o out.jpg";

const COMMANDS: [&str; 7] = ["pages-to-images", "export-svg", "export-markdown", "export-html", "export-docx", "export-csv", "encode-jpeg"];

pub fn dispatch() -> Option<Result<i32>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first()?;
    if !COMMANDS.contains(&cmd.as_str()) {
        return None;
    }
    Some(run(cmd, &args[1..]))
}

#[derive(Default)]
struct Args {
    input: Option<PathBuf>,
    out: Option<String>,
    flags: Vec<(String, String)>,
    switches: Vec<String>,
}

const SWITCHES: [&str; 2] = ["--multipage", "--444"];

impl Args {
    fn get(&self, k: &str) -> Option<&str> {
        self.flags.iter().rev().find(|f| f.0 == k).map(|f| f.1.as_str())
    }
    fn num(&self, k: &str, default: f64) -> Result<f64> {
        self.get(k).map_or(Ok(default), |v| v.parse().map_err(|_| anyhow!("{k}: not a number: {v}")))
    }
    fn on(&self, k: &str) -> bool {
        self.switches.iter().any(|s| s == k)
    }
    fn input(&self) -> Result<&Path> {
        self.input.as_deref().ok_or_else(|| anyhow!("no input file\n{USAGE}"))
    }
    fn out(&self) -> Result<&str> {
        self.out.as_deref().ok_or_else(|| anyhow!("-o is required\n{USAGE}"))
    }
    fn pages(&self, count: usize) -> Result<Vec<usize>> {
        match self.get("--pages") {
            Some(p) => parse_pages(p, count).map_err(|e| anyhow!("{e}")),
            None => Ok((0..count).collect()),
        }
    }
}

fn parse(args: &[String]) -> Result<Args> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-o" | "--out" => a.out = Some(it.next().ok_or_else(|| anyhow!("missing value for -o"))?.clone()),
            s if SWITCHES.contains(&s) => a.switches.push(s.to_owned()),
            s if s.starts_with("--") => a.flags.push((s.to_owned(), it.next().ok_or_else(|| anyhow!("missing value for {s}"))?.clone())),
            s => a.input = Some(s.into()),
        }
    }
    Ok(a)
}

fn scene(a: &Args) -> Result<Arc<pdfrust_scene::Document>> {
    let path = a.input()?;
    match a.get("--password") {
        Some(pw) => pdfrust_scene::Document::open_with_password(path, pw),
        None => pdfrust_scene::Document::open(path),
    }
    .map_err(|e| anyhow!("{}: {e}", path.display()))
}

/// `-o` with `{page}` for each of `pages` (one page may go without).
fn page_paths(out: &str, pages: &[usize]) -> Result<Vec<PathBuf>> {
    if pages.len() > 1 && !out.contains("{page}") {
        bail!("-o needs {{page}} for more than one page");
    }
    Ok(pages.iter().map(|&i| PathBuf::from(out.replace("{page}", &(i + 1).to_string()))).collect())
}

fn run(cmd: &str, args: &[String]) -> Result<i32> {
    let a = parse(args)?;
    let p = Progress::new();
    let e = |e: EditError| anyhow!("{e}");
    match cmd {
        "pages-to-images" => {
            let doc = scene(&a)?;
            let pages = a.pages(pdfrust_core::PageSource::page_count(&*doc))?;
            let color = match a.get("--color").unwrap_or("color") {
                "color" | "colour" => RasterColor::Color,
                "gray" | "grey" => RasterColor::Gray,
                "mono" | "bw" => RasterColor::Bilevel { threshold: a.num("--threshold", 128.0)?.clamp(0.0, 255.0) as u8 },
                s => bail!("unknown --color {s}"),
            };
            let compression = match a.get("--compression").unwrap_or("deflate") {
                "none" => TiffCompression::None,
                "packbits" => TiffCompression::PackBits,
                "deflate" => TiffCompression::Deflate,
                "g4" | "ccitt" => TiffCompression::Group4,
                s => bail!("unknown --compression {s}"),
            };
            let format = match a.get("--format").unwrap_or("png") {
                "png" => PageRaster::Png,
                "jpeg" | "jpg" => PageRaster::Jpeg { quality: a.num("--quality", 85.0)?.clamp(1.0, 100.0) as u8 },
                "tiff" | "tif" => PageRaster::Tiff { compression },
                s => bail!("unknown --format {s}"),
            };
            let dpi = a.num("--dpi", 150.0)? as f32;
            if a.on("--multipage") {
                if !matches!(format, PageRaster::Tiff { .. }) {
                    bail!("--multipage is for --format tiff");
                }
                let out = PathBuf::from(a.out()?);
                let bytes = export_pages_tiff(doc.raw_pdf(), &pages, dpi, color, compression, &out, &p).map_err(e)?;
                println!("{} pages -> {} ({bytes} bytes)", pages.len(), out.display());
            } else {
                let opts = PageExport { dpi, format, color };
                let targets = page_paths(a.out()?, &pages)?;
                let bytes = export_page_images(doc.raw_pdf(), &pages, &opts, &targets, &p).map_err(e)?;
                println!("{} pages, {bytes} bytes -> {}", pages.len(), targets.iter().map(|t| t.display().to_string()).collect::<Vec<_>>().join(", "));
            }
        }
        "export-svg" => {
            let doc = scene(&a)?;
            let pages = a.pages(pdfrust_core::PageSource::page_count(&*doc))?;
            let targets = page_paths(a.out()?, &pages)?;
            let (bytes, rasterized) = export_svg(&doc, &pages, a.num("--dpi", 150.0)? as f32, &targets, &p).map_err(e)?;
            println!("{} pages, {bytes} bytes, {rasterized} parts rasterized", pages.len());
        }
        "export-markdown" | "export-html" | "export-docx" => {
            let doc = scene(&a)?;
            let pages = a.pages(pdfrust_core::PageSource::page_count(&*doc))?;
            let format = match cmd {
                "export-markdown" => TextFormat::Markdown,
                "export-html" => TextFormat::Html,
                _ => TextFormat::Docx,
            };
            let out = PathBuf::from(a.out()?);
            let (bytes, tagged) = export_text_as(&doc, &pages, format, &out, &p).map_err(e)?;
            println!("{} ({bytes} bytes), from {}", out.display(), if tagged { "the structure tree" } else { "the page text (untagged)" });
        }
        "export-csv" => {
            let doc = scene(&a)?;
            let pages = a.pages(pdfrust_core::PageSource::page_count(&*doc))?;
            let delimiter = match a.get("--delimiter").unwrap_or("comma") {
                "comma" | "," => Delimiter::Comma,
                "semicolon" | ";" => Delimiter::Semicolon,
                "tab" => Delimiter::Tab,
                s => bail!("unknown --delimiter {s}"),
            };
            let source = match a.get("--area") {
                None => TableSource::Tagged,
                Some(s) => {
                    let v: Vec<f64> = s.split(',').map(|x| x.trim().parse()).collect::<Result<_, _>>().map_err(|_| anyhow!("--area: page,x0,y0,x1,y1"))?;
                    let [page, x0, y0, x1, y1] = v[..] else { bail!("--area: page,x0,y0,x1,y1") };
                    if page < 1.0 {
                        bail!("pages are 1-based");
                    }
                    TableSource::Area { page: page as usize - 1, rect: [x0, y0, x1, y1] }
                }
            };
            let out = PathBuf::from(a.out()?);
            match export_csv(&doc, &pages, source, delimiter, &out, &p) {
                Ok(rows) => println!("{rows} rows -> {}", out.display()),
                Err(EditError::NoPages) => bail!("no table found (no tagged tables, or no text in the area)"),
                Err(x) => return Err(e(x)),
            }
        }
        "encode-jpeg" => {
            let input = a.input()?;
            let data = std::fs::read(input)?;
            let mut dec = png::Decoder::new(std::io::Cursor::new(&data));
            dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
            let mut r = dec.read_info()?;
            let mut buf = vec![0; r.output_buffer_size().ok_or_else(|| anyhow!("image too large"))?];
            let f = r.next_frame(&mut buf)?;
            buf.truncate(f.buffer_size());
            let (px, color) = match f.color_type {
                png::ColorType::Grayscale => (buf, JpegColor::Gray),
                png::ColorType::GrayscaleAlpha => (buf.chunks_exact(2).map(|c| c[0]).collect(), JpegColor::Gray),
                png::ColorType::Rgb => (buf, JpegColor::Rgb),
                png::ColorType::Rgba => (buf.chunks_exact(4).flat_map(|c| [c[0], c[1], c[2]]).collect(), JpegColor::Rgb),
                png::ColorType::Indexed => bail!("palette image not expanded"),
            };
            let opts = JpegOptions {
                quality: a.num("--quality", 85.0)?.clamp(1.0, 100.0) as u8,
                subsampling: if a.on("--444") { Subsampling::S444 } else { Subsampling::S420 },
                dpi: None,
            };
            let t0 = std::time::Instant::now();
            let jpeg = encode_jpeg(&px, f.width, f.height, color, &opts).map_err(|s| anyhow!(s))?;
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            std::fs::write(a.out()?, &jpeg)?;
            println!("{}x{} -> {} bytes in {ms:.1} ms", f.width, f.height, jpeg.len());
        }
        _ => unreachable!(),
    }
    Ok(0)
}
