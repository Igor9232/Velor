//! Export: the text of pages (extracted by the caller, e.g. with
//! pdfrust-scene, so that no interpreter is needed here), the outline as
//! text or JSON, and the images of pages as they are embedded (JPEG data
//! as .jpg files, everything else decoded into PNG).

use std::io::Write;
use std::path::{Path, PathBuf};

use hayro_syntax::object::{Array, Dict, Name, Object, ObjectIdentifier, Stream};
use rustc_hash::FxHashSet;

use crate::outline::{outline_json, outline_text, read_outline};
use crate::{commit, temp_file, Doc, EditError, Progress};

/// Write `data` to `out` through a temporary file.
fn write_file(out: &Path, data: &[u8]) -> Result<u64, EditError> {
    let werr = |error: std::io::Error| EditError::Write { path: out.to_path_buf(), error };
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(werr)?;
    }
    let (tmp, mut f) = temp_file(out).map_err(werr)?;
    if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(werr(e));
    }
    drop(f);
    commit(&tmp, out, false)?;
    Ok(data.len() as u64)
}

/// The text of `pages` into a UTF-8 file: `text(page)` gives each page's
/// text (`None`: left empty); pages are separated by a form feed and a
/// line break. Returns the bytes written.
pub fn export_text(pages: &[usize], text: impl Fn(usize) -> Option<String>, out: &Path) -> Result<u64, EditError> {
    let mut s = String::new();
    for (i, &p) in pages.iter().enumerate() {
        if i > 0 {
            s.push_str("\u{c}\n");
        }
        if let Some(t) = text(p) {
            s.push_str(&t);
            if !t.ends_with('\n') {
                s.push('\n');
            }
        }
    }
    write_file(out, s.as_bytes())
}

/// How the outline is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlineFormat {
    /// Indented lines, the page number after a tab.
    Text,
    Json,
}

/// The document's outline into a file.
pub fn export_outline(doc: &Doc, format: OutlineFormat, out: &Path) -> Result<u64, EditError> {
    let tree = read_outline(doc);
    let s = match format {
        OutlineFormat::Text => outline_text(&tree),
        OutlineFormat::Json => outline_json(&tree) + "\n",
    };
    write_file(out, s.as_bytes())
}

/// What kind of file an embedded image is written as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    /// Its JPEG data, as it is.
    Jpeg,
    Png,
}

/// An image of a page, as it is embedded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageImage {
    /// Its name in the resources (of the page, or of a form on it).
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// What it can be written as (`None`: a kind this crate does not
    /// decode: JPEG 2000, JBIG2, CCITT, unusual colour spaces).
    pub format: Option<ImageFormat>,
    id: Option<ObjectIdentifier>,
}

fn image_streams<'a>(doc: &'a Doc, page: usize) -> Vec<(String, Stream<'a>)> {
    let pages = doc.pdf().pages();
    let Some(p) = pages.get(page) else { return Vec::new() };
    let xref = doc.pdf().xref();
    // The page's resources, inherited.
    let mut res = None;
    let mut cur = Some(p.raw().clone());
    for _ in 0..32 {
        let Some(d) = cur else { break };
        if let Some(r) = d.get::<Dict<'a>>(b"Resources") {
            res = Some(r);
            break;
        }
        cur = d.get_ref(b"Parent").and_then(|r| xref.get::<Dict<'a>>(r.into()));
    }
    let mut out = Vec::new();
    let mut seen = FxHashSet::default();
    let mut stack: Vec<(Dict<'a>, u32)> = res.into_iter().map(|r| (r, 0)).collect();
    while let Some((r, depth)) = stack.pop() {
        let Some(xo) = r.get::<Dict<'a>>(b"XObject") else { continue };
        for k in xo.keys() {
            let Some(s) = xo.get::<Stream<'a>>(&*k) else { continue };
            if let Some(id) = s.dict().obj_id() {
                if !seen.insert(id) {
                    continue;
                }
            }
            match s.dict().get::<Name<'_>>(b"Subtype").as_deref() {
                Some(b"Image") => out.push((String::from_utf8_lossy(&k).into_owned(), s)),
                Some(b"Form") if depth < 8 => {
                    if let Some(fr) = s.dict().get::<Dict<'a>>(b"Resources") {
                        stack.push((fr, depth + 1));
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn filters(d: &Dict<'_>) -> Vec<Vec<u8>> {
    match d.get::<Object<'_>>(b"Filter") {
        Some(Object::Name(n)) => vec![n.to_vec()],
        Some(Object::Array(a)) => a.iter::<Name<'_>>().map(|n| n.to_vec()).collect(),
        _ => Vec::new(),
    }
}

/// How an image's samples become PNG pixels.
enum Colors {
    Gray,
    Rgb,
    Cmyk,
    /// Palette (RGB) of an indexed image.
    Palette(Vec<u8>),
}

fn colors(doc: &Doc, d: &Dict<'_>) -> Option<Colors> {
    if d.get::<bool>(b"ImageMask") == Some(true) {
        return Some(Colors::Gray);
    }
    let cs = d.get::<Object<'_>>(b"ColorSpace")?;
    space(doc, &cs, 0)
}

fn space(doc: &Doc, cs: &Object<'_>, depth: u32) -> Option<Colors> {
    if depth > 4 {
        return None;
    }
    let by_components = |n: i64| match n {
        1 => Some(Colors::Gray),
        3 => Some(Colors::Rgb),
        4 => Some(Colors::Cmyk),
        _ => None,
    };
    match cs {
        Object::Name(n) => match &**n {
            b"DeviceGray" | b"CalGray" | b"G" => Some(Colors::Gray),
            b"DeviceRGB" | b"CalRGB" | b"RGB" => Some(Colors::Rgb),
            b"DeviceCMYK" | b"CMYK" => Some(Colors::Cmyk),
            _ => None,
        },
        Object::Array(a) => {
            let items: Vec<Object<'_>> = a.iter::<Object<'_>>().collect();
            let Some(Object::Name(kind)) = items.first() else { return None };
            match &**kind {
                b"ICCBased" => {
                    let s = a.iter::<Stream<'_>>().next()?;
                    by_components(s.dict().get::<i64>(b"N")?)
                }
                b"CalGray" => Some(Colors::Gray),
                b"CalRGB" | b"Lab" => Some(Colors::Rgb).filter(|_| &**kind == b"CalRGB"),
                b"Indexed" | b"I" => {
                    let base = space(doc, items.get(1)?, depth + 1)?;
                    let lookup: Vec<u8> = match items.get(3)? {
                        Object::String(s) => s.as_bytes().to_vec(),
                        Object::Stream(s) => s.decoded().ok()?.into_owned(),
                        _ => return None,
                    };
                    let rgb: Vec<u8> = match base {
                        Colors::Rgb => lookup,
                        Colors::Gray => lookup.iter().flat_map(|&g| [g, g, g]).collect(),
                        Colors::Cmyk => lookup.chunks_exact(4).flat_map(|c| cmyk(c[0], c[1], c[2], c[3])).collect(),
                        Colors::Palette(_) => return None,
                    };
                    Some(Colors::Palette(rgb))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn cmyk(c: u8, m: u8, y: u8, k: u8) -> [u8; 3] {
    let f = |v: u8| ((255 - u32::from(v)) * (255 - u32::from(k)) / 255) as u8;
    [f(c), f(m), f(y)]
}

fn format_of(doc: &Doc, s: &Stream<'_>) -> Option<ImageFormat> {
    let d = s.dict();
    let f = filters(d);
    if f.last().is_some_and(|l| l == b"DCTDecode" || l == b"DCT") {
        return Some(ImageFormat::Jpeg).filter(|_| f.len() == 1);
    }
    if f.iter().any(|f| matches!(f.as_slice(), b"JPXDecode" | b"JBIG2Decode" | b"CCITTFaxDecode" | b"CCF")) {
        return None;
    }
    colors(doc, d)?;
    Some(ImageFormat::Png)
}

/// The images drawn on page `page` (directly, or by forms on it).
pub fn page_images(doc: &Doc, page: usize) -> Vec<PageImage> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        image_streams(doc, page)
            .into_iter()
            .map(|(name, s)| PageImage {
                name,
                width: s.dict().get::<u32>(b"Width").unwrap_or(0),
                height: s.dict().get::<u32>(b"Height").unwrap_or(0),
                format: format_of(doc, &s),
                id: s.dict().obj_id(),
            })
            .collect()
    }))
    .unwrap_or_default()
}

/// PNG data of an image stream.
fn png_of(doc: &Doc, s: &Stream<'_>) -> Option<Vec<u8>> {
    let d = s.dict();
    let (w, h) = (d.get::<u32>(b"Width")?, d.get::<u32>(b"Height")?);
    let mask = d.get::<bool>(b"ImageMask") == Some(true);
    let bpc = if mask { 1 } else { d.get::<u8>(b"BitsPerComponent").unwrap_or(8) };
    let data = s.decoded().ok()?;
    let colors = colors(doc, d)?;
    let invert = d.get::<Array<'_>>(b"Decode").is_some_and(|a| a.iter::<f64>().next() == Some(1.0));
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w, h);
        let depth = match bpc {
            1 => png::BitDepth::One,
            2 => png::BitDepth::Two,
            4 => png::BitDepth::Four,
            8 => png::BitDepth::Eight,
            16 => png::BitDepth::Sixteen,
            _ => return None,
        };
        let row_bits = |n: usize| (w as usize * n * usize::from(bpc)).div_ceil(8);
        let pixels: Vec<u8> = match colors {
            Colors::Gray => {
                e.set_color(png::ColorType::Grayscale);
                e.set_depth(depth);
                let mut p = data.get(..row_bits(1) * h as usize)?.to_vec();
                if invert != mask {
                    // A mask's 0 is painted (black); /Decode [1 0] inverts.
                    p.iter_mut().for_each(|b| *b = !*b);
                }
                p
            }
            Colors::Rgb => {
                e.set_color(png::ColorType::Rgb);
                e.set_depth(depth);
                if bpc < 8 {
                    return None;
                }
                data.get(..row_bits(3) * h as usize)?.to_vec()
            }
            Colors::Cmyk => {
                if bpc != 8 {
                    return None;
                }
                e.set_color(png::ColorType::Rgb);
                e.set_depth(png::BitDepth::Eight);
                data.get(..w as usize * h as usize * 4)?.chunks_exact(4).flat_map(|c| cmyk(c[0], c[1], c[2], c[3])).collect()
            }
            Colors::Palette(pal) => {
                if bpc > 8 {
                    return None;
                }
                e.set_color(png::ColorType::Indexed);
                e.set_depth(depth);
                let n = (pal.len() / 3).clamp(1, 1 << bpc);
                e.set_palette(pal[..n * 3].to_vec());
                data.get(..row_bits(1) * h as usize)?.to_vec()
            }
        };
        let mut wr = e.write_header().ok()?;
        wr.write_image_data(&pixels).ok()?;
    }
    Some(out)
}

/// The images of `pages` into folder `dir` as `{stem}-p{page}-{n}.jpg` or
/// `.png` (an image drawn on several pages once). Returns the files
/// written and how many images were left out (kinds not decoded here).
pub fn extract_images(doc: &Doc, pages: &[usize], dir: &Path, stem: &str) -> Result<(Vec<PathBuf>, usize), EditError> {
    crate::check_pages(doc, pages)?;
    let mut files = Vec::new();
    let mut skipped = 0;
    let mut seen = FxHashSet::default();
    for &page in pages {
        let streams = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| image_streams(doc, page))).unwrap_or_default();
        let mut n = 0;
        for (_, s) in streams {
            if let Some(id) = s.dict().obj_id() {
                if !seen.insert(id) {
                    continue;
                }
            }
            let data = match format_of(doc, &s) {
                Some(ImageFormat::Jpeg) => Some((s.raw_data().into_owned(), "jpg")),
                Some(ImageFormat::Png) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| png_of(doc, &s))).ok().flatten().map(|d| (d, "png")),
                None => None,
            };
            let Some((data, ext)) = data else {
                skipped += 1;
                continue;
            };
            n += 1;
            let out = dir.join(format!("{stem}-p{}-{n}.{ext}", page + 1));
            write_file(&out, &data)?;
            files.push(out);
        }
    }
    Ok((files, skipped))
}

impl PageImage {
    /// Whether this is the image object `other` is (the same image drawn on
    /// two pages).
    pub fn same_as(&self, other: &PageImage) -> bool {
        self.id.is_some() && self.id == other.id
    }
}

// ------------------------------------------------------------ page images

/// The colours of exported page images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RasterColor {
    #[default]
    Color,
    Gray,
    /// One bit: pixels darker than `threshold` (0..=255) black. TIFF only
    /// (PNG and JPEG get gray).
    Bilevel { threshold: u8 },
}

/// The file format of exported page images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageRaster {
    Png,
    /// Baseline JPEG at `quality` (1..=100), 4:2:0.
    Jpeg { quality: u8 },
    Tiff { compression: crate::TiffCompression },
}

/// How pages are exported as images.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageExport {
    pub dpi: f32,
    pub format: PageRaster,
    pub color: RasterColor,
}

impl PageExport {
    /// The file extension of the format.
    pub fn extension(&self) -> &'static str {
        match self.format {
            PageRaster::Png => "png",
            PageRaster::Jpeg { .. } => "jpg",
            PageRaster::Tiff { .. } => "tif",
        }
    }
}

/// Page `page` of `pdf` rendered by the CPU renderer at `dpi` on white:
/// width, height and RGBA pixels.
pub fn render_page(pdf: &hayro_syntax::Pdf, page: usize, dpi: f32) -> Result<(u32, u32, Vec<u8>), EditError> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};
    let all = pdf.pages();
    let p = all.get(page).ok_or(EditError::PageOutOfRange { page, count: all.len() })?;
    let scale = dpi.clamp(1.0, 2400.0) / 72.0 * p.user_unit();
    let pix = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let settings = PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE };
        hayro::render(p, &RenderCache::new(), &InterpreterSettings::default(), &RenderSettings::default(), &settings)
    }))
    .map_err(|_| EditError::Open { path: PathBuf::new(), reason: format!("page {} could not be rendered", page + 1) })?;
    Ok((pix.width() as u32, pix.height() as u32, pix.data_as_u8_slice().to_vec()))
}

fn page_samples(w: u32, h: u32, rgba: &[u8], color: RasterColor) -> (crate::TiffPixels, Vec<u8>) {
    match color {
        RasterColor::Color => (crate::TiffPixels::Rgb, crate::tiff::rgba_to_rgb(rgba)),
        RasterColor::Gray => (crate::TiffPixels::Gray, crate::tiff::rgba_to_gray(rgba)),
        RasterColor::Bilevel { threshold } => {
            (crate::TiffPixels::Bilevel, crate::tiff::threshold_bits(&crate::tiff::rgba_to_gray(rgba), w as usize, h as usize, threshold))
        }
    }
}

/// One page image (`w x h` RGBA) as file data.
pub fn encode_page_image(w: u32, h: u32, rgba: &[u8], opts: &PageExport) -> Result<Vec<u8>, String> {
    let dpi = f64::from(opts.dpi);
    let gray = || crate::tiff::rgba_to_gray(rgba);
    match opts.format {
        PageRaster::Png => {
            let mut out = Vec::new();
            {
                let mut e = png::Encoder::new(&mut out, w, h);
                let ppm = (dpi / 0.0254).round() as u32;
                e.set_pixel_dims(Some(png::PixelDimensions { xppu: ppm, yppu: ppm, unit: png::Unit::Meter }));
                e.set_depth(png::BitDepth::Eight);
                let data = match opts.color {
                    RasterColor::Color => {
                        e.set_color(png::ColorType::Rgb);
                        crate::tiff::rgba_to_rgb(rgba)
                    }
                    _ => {
                        e.set_color(png::ColorType::Grayscale);
                        gray()
                    }
                };
                let mut wr = e.write_header().map_err(|e| e.to_string())?;
                wr.write_image_data(&data).map_err(|e| e.to_string())?;
            }
            Ok(out)
        }
        PageRaster::Jpeg { quality } => {
            let d = dpi.round().clamp(1.0, 65535.0) as u16;
            let o = crate::JpegOptions { quality, subsampling: crate::Subsampling::S420, dpi: Some((d, d)) };
            match opts.color {
                RasterColor::Color => crate::encode_jpeg(&crate::tiff::rgba_to_rgb(rgba), w, h, crate::JpegColor::Rgb, &o),
                _ => crate::encode_jpeg(&gray(), w, h, crate::JpegColor::Gray, &o),
            }
        }
        PageRaster::Tiff { compression } => {
            let (pixels, data) = page_samples(w, h, rgba, opts.color);
            crate::write_tiff(&[crate::TiffPage { width: w, height: h, pixels, data: &data, dpi: (dpi, dpi) }], compression)
        }
    }
}

/// `pages` of `pdf` rendered and written one per file of `targets`;
/// returns the bytes written.
pub fn export_page_images(pdf: &hayro_syntax::Pdf, pages: &[usize], opts: &PageExport, targets: &[PathBuf], progress: &Progress) -> Result<u64, EditError> {
    progress.set(0, pages.len());
    let mut bytes = 0;
    for (k, (&i, out)) in pages.iter().zip(targets).enumerate() {
        if progress.is_cancelled() {
            return Err(EditError::Cancelled);
        }
        let (w, h, rgba) = render_page(pdf, i, opts.dpi)?;
        let data = encode_page_image(w, h, &rgba, opts).map_err(|reason| EditError::Open { path: out.clone(), reason })?;
        bytes += write_file(out, &data)?;
        progress.set(k + 1, pages.len());
    }
    Ok(bytes)
}

/// `pages` of `pdf` rendered into one multi-page TIFF file `out`.
pub fn export_pages_tiff(
    pdf: &hayro_syntax::Pdf,
    pages: &[usize],
    dpi: f32,
    color: RasterColor,
    compression: crate::TiffCompression,
    out: &Path,
    progress: &Progress,
) -> Result<u64, EditError> {
    progress.set(0, pages.len());
    let mut rendered = Vec::with_capacity(pages.len());
    for (k, &i) in pages.iter().enumerate() {
        if progress.is_cancelled() {
            return Err(EditError::Cancelled);
        }
        let (w, h, rgba) = render_page(pdf, i, dpi)?;
        let (px, data) = page_samples(w, h, &rgba, color);
        rendered.push((w, h, px, data));
        progress.set(k + 1, pages.len());
    }
    let d = f64::from(dpi);
    let tp: Vec<crate::TiffPage<'_>> =
        rendered.iter().map(|(w, h, px, data)| crate::TiffPage { width: *w, height: *h, pixels: *px, data, dpi: (d, d) }).collect();
    let file = crate::write_tiff(&tp, compression).map_err(|reason| EditError::Open { path: out.to_path_buf(), reason })?;
    write_file(out, &file)
}

// --------------------------------------------------------------------- SVG

/// An image embedded into SVG: PNG, or JPEG (quality 90) for an opaque
/// picture of at least 64 x 64 pixels when that is smaller.
pub fn svg_image(img: &pdfrust_scene::SvgImage<'_>) -> Option<(&'static str, Vec<u8>)> {
    let mut png_data = Vec::new();
    {
        let mut e = png::Encoder::new(&mut png_data, img.width, img.height);
        e.set_depth(png::BitDepth::Eight);
        let rgb;
        let data: &[u8] = if img.opaque {
            e.set_color(png::ColorType::Rgb);
            rgb = crate::tiff::rgba_to_rgb(img.rgba);
            &rgb
        } else {
            e.set_color(png::ColorType::Rgba);
            img.rgba
        };
        let mut wr = e.write_header().ok()?;
        wr.write_image_data(data).ok()?;
    }
    if img.opaque && img.width * img.height >= 64 * 64 {
        let o = crate::JpegOptions { quality: 90, ..crate::JpegOptions::default() };
        if let Ok(j) = crate::encode_jpeg(&crate::tiff::rgba_to_rgb(img.rgba), img.width, img.height, crate::JpegColor::Rgb, &o) {
            if j.len() < png_data.len() {
                return Some(("image/jpeg", j));
            }
        }
    }
    Some(("image/png", png_data))
}

/// `pages` of `doc` as SVG files `targets` (the parts SVG cannot express
/// rasterized at `raster_dpi`). Returns the bytes written and how many
/// parts were rasterized.
pub fn export_svg(doc: &pdfrust_scene::Document, pages: &[usize], raster_dpi: f32, targets: &[PathBuf], progress: &Progress) -> Result<(u64, usize), EditError> {
    progress.set(0, pages.len());
    let (mut bytes, mut rasterized) = (0, 0);
    let opts = pdfrust_scene::SvgOptions { raster_dpi };
    for (k, (&i, out)) in pages.iter().zip(targets).enumerate() {
        if progress.is_cancelled() {
            return Err(EditError::Cancelled);
        }
        let (svg, st) = doc.page_svg(i, &opts, &mut svg_image).map_err(|e| EditError::Open { path: out.clone(), reason: e.to_string() })?;
        rasterized += st.rasterized;
        bytes += write_file(out, svg.as_bytes())?;
        progress.set(k + 1, pages.len());
    }
    Ok((bytes, rasterized))
}

// -------------------------------------------------------------- text exports

/// A text-oriented export format (see `textexport.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    Markdown,
    Html,
    Docx,
}

/// `pages` of `doc` as Markdown, HTML or Word into `out`. Returns the
/// bytes written and whether the structure tree was used.
pub fn export_text_as(doc: &pdfrust_scene::Document, pages: &[usize], format: TextFormat, out: &Path, progress: &Progress) -> Result<(u64, bool), EditError> {
    let d = crate::textexport::text_document(doc, pages, &|| progress.is_cancelled())?;
    let data = match format {
        TextFormat::Markdown => crate::textexport::to_markdown(&d).into_bytes(),
        TextFormat::Html => crate::textexport::to_html(&d).into_bytes(),
        TextFormat::Docx => crate::docx::to_docx(&d).map_err(|reason| EditError::Open { path: out.to_path_buf(), reason })?,
    };
    Ok((write_file(out, &data)?, d.tagged))
}

/// Where the tables of a CSV export come from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TableSource {
    /// The tables of the structure tree (tagged documents).
    Tagged,
    /// The characters of a rectangle of a page (0-based; page space,
    /// points, y down: x0, y0, x1, y1).
    Area { page: usize, rect: [f64; 4] },
}

/// Tables of `doc` as CSV into `out` (UTF-8 with a byte order mark, so
/// that spreadsheet programs read the characters right). Returns the rows
/// written; no table at all is [`EditError::NoPages`].
pub fn export_csv(
    doc: &pdfrust_scene::Document,
    pages: &[usize],
    source: TableSource,
    delimiter: crate::Delimiter,
    out: &Path,
    progress: &Progress,
) -> Result<usize, EditError> {
    let rows = match source {
        TableSource::Tagged => {
            let d = crate::textexport::text_document(doc, pages, &|| progress.is_cancelled())?;
            if !d.tagged {
                return Err(EditError::NoPages);
            }
            crate::textexport::table_rows(&d)
        }
        TableSource::Area { page, rect } => {
            let t = doc.page_text(page).map_err(|e| EditError::Open { path: out.to_path_buf(), reason: e.to_string() })?;
            crate::textexport::table_in_area(&t, rect, None).unwrap_or_default()
        }
    };
    if rows.is_empty() {
        return Err(EditError::NoPages);
    }
    let mut data = "\u{feff}".to_owned();
    data.push_str(&crate::textexport::to_csv(&rows, delimiter));
    write_file(out, data.as_bytes())?;
    Ok(rows.len())
}

#[cfg(test)]
mod page_tests {
    use super::*;

    fn pdf() -> hayro_syntax::Pdf {
        let bytes = pdfrust_scene::testpdf::simple(2, &[], |_| Vec::new()).finish(1);
        hayro_syntax::Pdf::new(bytes).unwrap()
    }

    #[test]
    fn pages_in_every_format() {
        let pdf = pdf();
        let (w, h, rgba) = render_page(&pdf, 0, 36.0).unwrap();
        assert_eq!((w, h), (200, 300));
        for format in [PageRaster::Png, PageRaster::Jpeg { quality: 80 }, PageRaster::Tiff { compression: crate::TiffCompression::Deflate }] {
            for color in [RasterColor::Color, RasterColor::Gray, RasterColor::Bilevel { threshold: 128 }] {
                let o = PageExport { dpi: 36.0, format, color };
                let data = encode_page_image(w, h, &rgba, &o).unwrap();
                match format {
                    PageRaster::Png => assert!(data.starts_with(b"\x89PNG")),
                    PageRaster::Jpeg { .. } => {
                        let n = if color == RasterColor::Color { 3 } else { 1 };
                        let back = crate::jpeg_enc::check::decode_jpeg(&data, w, h, n).unwrap();
                        assert_eq!(back.len(), (w * h * n) as usize);
                    }
                    PageRaster::Tiff { .. } => {
                        let p = crate::tiff::read::pages(&data);
                        assert_eq!(p[0].tags[&256], vec![w]);
                        if let RasterColor::Bilevel { .. } = color {
                            // The grey bar (0.8) is white at threshold 128,
                            // the heading black: some bits set, most not.
                            let set: u32 = p[0].samples.iter().map(|b| b.count_ones()).sum();
                            assert!(set > 0 && (set as usize) < (w * h / 4) as usize, "{set}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_multi_page_tiff() {
        let pdf = pdf();
        let dir = std::env::temp_dir().join(format!("pdfrust-tiff-{}", std::process::id()));
        let out = dir.join("all.tif");
        export_pages_tiff(&pdf, &[0, 1], 24.0, RasterColor::Bilevel { threshold: 160 }, crate::TiffCompression::Group4, &out, &Progress::new()).unwrap();
        let p = crate::tiff::read::pages(&std::fs::read(&out).unwrap());
        assert_eq!(p.len(), 2);
        assert_eq!(p[1].tags[&259], vec![4]);
        assert_eq!(p[1].tags[&297], vec![1, 2]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn svg_and_text_files() {
        let bytes = pdfrust_scene::testpdf::simple(2, &[], |_| Vec::new()).finish(1);
        let doc = pdfrust_scene::Document::from_bytes(std::sync::Arc::new(bytes)).unwrap();
        let dir = std::env::temp_dir().join(format!("pdfrust-svgtext-{}", std::process::id()));
        let t = vec![dir.join("a.svg"), dir.join("b.svg")];
        export_svg(&doc, &[0, 1], 96.0, &t, &Progress::new()).unwrap();
        let s = std::fs::read_to_string(&t[1]).unwrap();
        assert!(s.starts_with("<?xml") && s.contains("<svg") && s.contains("<use "));
        let md = dir.join("t.md");
        let (_, tagged) = export_text_as(&doc, &[0, 1], TextFormat::Markdown, &md, &Progress::new()).unwrap();
        assert!(!tagged);
        let m = std::fs::read_to_string(&md).unwrap();
        assert!(m.contains("Page 1") && m.contains("<!-- page 2 -->") && m.contains("Page 2"), "{m}");
        let docx = dir.join("t.docx");
        export_text_as(&doc, &[0], TextFormat::Docx, &docx, &Progress::new()).unwrap();
        let e = crate::zip::read::entries(&std::fs::read(&docx).unwrap());
        assert!(e.iter().any(|(n, d)| n == "word/document.xml" && String::from_utf8_lossy(d).contains("Page 1")));
        let r = export_csv(&doc, &[0], TableSource::Tagged, crate::Delimiter::Comma, &dir.join("x.csv"), &Progress::new());
        assert!(matches!(r, Err(EditError::NoPages)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
