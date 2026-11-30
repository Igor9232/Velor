//! New documents: from images (PNG with alpha, 16-bit and palettes; JPEG
//! as it is, CMYK too), blank ones, and from plain text; and images added
//! to a document as new pages.

use std::io::{BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};

use crate::boxes::paper;
use crate::stamp::{StampFont, TextFont};
use crate::writer::extras::{entries, serialize, Body, Extras, Obj, Refs, Synthetic};
use crate::writer::{CatalogFrom, OutPage};
use crate::{commit, temp_file, Doc, EditError, Options, Outcome, Progress};

/// An image's pixel size and resolution (dots per inch, if it says).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageInfo {
    pub width: u32,
    pub height: u32,
    pub dpi: Option<(f64, f64)>,
}

/// How an image becomes a page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImageFit {
    /// The page is the image at its resolution (this one when the image
    /// does not say).
    Dpi(f64),
    /// The image fitted into a page of this size (points), within
    /// `margin` points; `orient`: the page turned to landscape for wide
    /// images.
    Page { size: (f64, f64), margin: f64, orient: bool },
}

impl Default for ImageFit {
    fn default() -> Self {
        ImageFit::Page { size: paper::A4, margin: 0.0, orient: true }
    }
}

fn be16(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?]))
}

/// A JPEG's size, components, resolution and whether it is an Adobe
/// (inverted CMYK) file.
fn jpeg_info(d: &[u8]) -> Option<(ImageInfo, u8, bool)> {
    if !d.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    let (mut dpi, mut adobe) = (None, false);
    while i + 4 <= d.len() {
        if d[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = d[i + 1];
        if m == 0xFF || m == 0x01 || (0xD0..=0xD7).contains(&m) {
            i += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = be16(d, i + 2)? as usize;
        let seg = d.get(i + 4..i + 2 + len)?;
        match m {
            0xE0 if seg.starts_with(b"JFIF\0") && seg.len() >= 12 => {
                let (x, y) = (f64::from(be16(seg, 8)?), f64::from(be16(seg, 10)?));
                dpi = match seg[7] {
                    1 if x > 0.0 && y > 0.0 => Some((x, y)),
                    2 if x > 0.0 && y > 0.0 => Some((x * 2.54, y * 2.54)),
                    _ => None,
                };
            }
            0xEE if seg.starts_with(b"Adobe") => adobe = true,
            0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => {
                if seg.first() != Some(&8) {
                    return None;
                }
                let (h, w, n) = (be16(seg, 1)?, be16(seg, 3)?, *seg.get(5)?);
                return Some((ImageInfo { width: u32::from(w), height: u32::from(h), dpi }, n, adobe));
            }
            0xDA => return None,
            _ => {}
        }
        i += 2 + len;
    }
    None
}

/// An image XObject of `data` (PNG or JPEG) as a new object.
pub(crate) fn image_xobject(extras: &mut Extras, data: &[u8]) -> Result<(usize, ImageInfo), String> {
    let base = |w: u32, h: u32, cs: Obj, bpc: u8| -> Vec<(Vec<u8>, Obj)> {
        vec![
            (b"Type".to_vec(), Obj::name("XObject")),
            (b"Subtype".to_vec(), Obj::name("Image")),
            (b"Width".to_vec(), Obj::Int(i64::from(w))),
            (b"Height".to_vec(), Obj::Int(i64::from(h))),
            (b"ColorSpace".to_vec(), cs),
            (b"BitsPerComponent".to_vec(), Obj::Int(i64::from(bpc))),
        ]
    };
    if data.starts_with(&[0xFF, 0xD8]) {
        let (info, n, adobe) = jpeg_info(data).ok_or("not a JPEG image that PDF can show (8 bits per component)")?;
        let cs = match n {
            1 => "DeviceGray",
            3 => "DeviceRGB",
            4 => "DeviceCMYK",
            _ => return Err("a JPEG image with an unusual number of components".into()),
        };
        let mut dict = base(info.width, info.height, Obj::name(cs), 8);
        dict.push((b"Filter".to_vec(), Obj::name("DCTDecode")));
        if n == 4 && adobe {
            dict.push((b"Decode".to_vec(), Obj::nums(&[1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0])));
        }
        return Ok((extras.add(Body::Stream(dict, data.to_vec())), info));
    }
    if !data.starts_with(b"\x89PNG") {
        return Err("not a PNG or JPEG image".into());
    }
    let err = |e: png::DecodingError| e.to_string();
    let head = png::Decoder::new(Cursor::new(data)).read_info().map_err(err)?;
    let i = head.info();
    let dpi = i.pixel_dims.filter(|p| p.unit == png::Unit::Meter && p.xppu > 0 && p.yppu > 0).map(|p| (f64::from(p.xppu) * 0.0254, f64::from(p.yppu) * 0.0254));
    let indexed = i.color_type == png::ColorType::Indexed && i.trns.is_none();
    let palette = i.palette.as_ref().map(|p| p.to_vec());
    drop(head);
    let mut dec = png::Decoder::new(Cursor::new(data));
    dec.set_transformations(if indexed { png::Transformations::IDENTITY } else { png::Transformations::EXPAND });
    let mut reader = dec.read_info().map_err(err)?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("image too large")?];
    let out = reader.next_frame(&mut buf).map_err(err)?;
    buf.truncate(out.buffer_size());
    let (w, h) = (out.width, out.height);
    let info = ImageInfo { width: w, height: h, dpi };
    let bpc = out.bit_depth as u8;
    if indexed {
        let pal = palette.ok_or("palette image without a palette")?;
        let hival = (pal.len() / 3).max(1) - 1;
        let cs = Obj::Array(vec![Obj::name("Indexed"), Obj::name("DeviceRGB"), Obj::Int(hival as i64), Obj::Str(pal)]);
        return Ok((extras.add(Body::flate(base(w, h, cs, bpc), &buf)), info));
    }
    let (channels, alpha, cs) = match out.color_type {
        png::ColorType::Grayscale => (1, false, "DeviceGray"),
        png::ColorType::GrayscaleAlpha => (2, true, "DeviceGray"),
        png::ColorType::Rgb => (3, false, "DeviceRGB"),
        png::ColorType::Rgba => (4, true, "DeviceRGB"),
        png::ColorType::Indexed => return Err("palette image not expanded".into()),
    };
    let bytes = usize::from(bpc / 8).max(1);
    let mut dict = base(w, h, Obj::name(cs), bpc);
    if alpha {
        let px = channels * bytes;
        let (mut color, mut mask) = (Vec::with_capacity(buf.len()), Vec::with_capacity(buf.len() / channels));
        for p in buf.chunks_exact(px) {
            color.extend_from_slice(&p[..px - bytes]);
            mask.extend_from_slice(&p[px - bytes..]);
        }
        if mask.chunks(bytes).any(|a| a.iter().any(|&b| b != 0xFF)) {
            let m = extras.add(Body::flate(base(w, h, Obj::name("DeviceGray"), bpc), &mask));
            dict.push((b"SMask".to_vec(), Obj::Ref(m)));
        }
        return Ok((extras.add(Body::flate(dict, &color)), info));
    }
    Ok((extras.add(Body::flate(dict, &buf)), info))
}

/// The page dictionary of an image page.
pub(crate) fn image_page(extras: &mut Extras, data: &[u8], fit: ImageFit) -> Result<Vec<(Vec<u8>, Obj)>, String> {
    let (k, info) = image_xobject(extras, data)?;
    let (iw, ih) = (f64::from(info.width.max(1)), f64::from(info.height.max(1)));
    let (pw, ph, x, y, w, h) = match fit {
        ImageFit::Dpi(default) => {
            let (dx, dy) = info.dpi.unwrap_or((default, default));
            let (w, h) = (iw * 72.0 / dx.max(1.0), ih * 72.0 / dy.max(1.0));
            (w, h, 0.0, 0.0, w, h)
        }
        ImageFit::Page { size, margin, orient } => {
            let (mut pw, mut ph) = size;
            if orient && (iw > ih) != (pw > ph) {
                std::mem::swap(&mut pw, &mut ph);
            }
            let (aw, ah) = ((pw - 2.0 * margin).max(1.0), (ph - 2.0 * margin).max(1.0));
            let s = (aw / iw).min(ah / ih);
            let (w, h) = (iw * s, ih * s);
            (pw, ph, (pw - w) / 2.0, (ph - h) / 2.0, w, h)
        }
    };
    let mut c = b"q ".to_vec();
    for v in [w, 0.0, 0.0, h, x, y] {
        crate::writer::extras::num(&mut c, v);
        c.push(b' ');
    }
    c.extend_from_slice(b"cm /Im0 Do Q\n");
    let content = extras.add(Body::Stream(Vec::new(), c));
    Ok(vec![
        (b"MediaBox".to_vec(), Obj::nums(&[0.0, 0.0, pw, ph])),
        (b"Resources".to_vec(), Obj::Dict(vec![(b"XObject".to_vec(), Obj::Dict(vec![(b"Im0".to_vec(), Obj::Ref(k))]))])),
        (b"Contents".to_vec(), Obj::Ref(content)),
    ])
}

pub(crate) fn read_image(path: &Path) -> Result<Vec<u8>, EditError> {
    std::fs::read(path).map_err(|e| EditError::Open { path: path.to_path_buf(), reason: e.to_string() })
}

/// A new document with one page per image of `images`.
pub fn create_from_images(images: &[PathBuf], fit: ImageFit, out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    if images.is_empty() {
        return Err(EditError::NoPages);
    }
    let mut extras = Extras::default();
    let mut pages = Vec::new();
    for p in images {
        let data = read_image(p)?;
        pages.push(image_page(&mut extras, &data, fit).map_err(|reason| EditError::Open { path: p.clone(), reason })?);
    }
    write_new(pages, extras, out, progress)
}

/// A new document with one page per image of `images` (PNG or JPEG data,
/// e.g. from the clipboard).
pub fn create_from_image_data(images: &[Vec<u8>], fit: ImageFit, out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    if images.is_empty() {
        return Err(EditError::NoPages);
    }
    let mut extras = Extras::default();
    let mut pages = Vec::new();
    for data in images {
        pages.push(image_page(&mut extras, data, fit).map_err(|reason| EditError::Open { path: PathBuf::new(), reason })?);
    }
    write_new(pages, extras, out, progress)
}

/// A device-independent bitmap (the Windows clipboard's `CF_DIB`: a
/// BITMAPINFOHEADER or a later version, colour masks or a palette, the
/// pixels) as PNG data: 1, 4 and 8 bits with a palette, 16 bits (5-5-5 or
/// with masks), 24 and 32 bits (with masks; a 32-bit image whose alpha
/// bytes are all zero is opaque), bottom-up or top-down rows; resolution
/// kept. Compressed bitmaps (RLE, JPEG, PNG) are refused.
pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>, String> {
    let u32le = |o: usize| dib.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let u16le = |o: usize| dib.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let bad = || "not a bitmap this can read".to_owned();
    let header = u32le(0).ok_or_else(bad)? as usize;
    if header < 40 || header > dib.len() {
        return Err(bad());
    }
    let w = u32le(4).ok_or_else(bad)? as i32;
    let h = u32le(8).ok_or_else(bad)? as i32;
    let bits = u16le(14).ok_or_else(bad)?;
    let compression = u32le(16).ok_or_else(bad)?;
    let ppm = (u32le(24).unwrap_or(0), u32le(28).unwrap_or(0));
    let used = u32le(32).unwrap_or(0) as usize;
    if w <= 0 || h == 0 || w > 1 << 16 || h.unsigned_abs() > 1 << 16 {
        return Err(bad());
    }
    let (w, top_down, hh) = (w as usize, h < 0, h.unsigned_abs() as usize);
    // Colour masks: in the header (version 4 and later), or after a
    // 40-byte header with BI_BITFIELDS.
    let mut masks = match bits {
        16 => [0x7C00, 0x03E0, 0x001F, 0],
        32 => [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000],
        _ => [0; 4],
    };
    let mut table = header;
    match compression {
        0 => {}
        3 | 6 => {
            let at = if header >= 52 { 40 } else { header };
            for (k, m) in masks.iter_mut().enumerate().take(if compression == 6 || header >= 56 { 4 } else { 3 }) {
                *m = u32le(at + 4 * k).ok_or_else(bad)?;
            }
            if header == 40 {
                table += if compression == 6 { 16 } else { 12 };
            }
            if bits == 32 && compression == 3 && header < 56 {
                masks[3] = 0;
            }
        }
        _ => return Err("a compressed bitmap".into()),
    }
    let colors = if bits <= 8 { if used > 0 { used.min(256) } else { 1 << bits } } else { 0 };
    let palette: Vec<[u8; 3]> = (0..colors).map(|i| dib.get(table + 4 * i..table + 4 * i + 3).map_or([0; 3], |c| [c[2], c[1], c[0]])).collect();
    let pixels_at = table + 4 * colors;
    let stride = (w * usize::from(bits)).div_ceil(32) * 4;
    if dib.len() < pixels_at + stride * hh {
        return Err("the bitmap is short".into());
    }
    let channel = |v: u32, m: u32| -> u8 {
        if m == 0 {
            return 255;
        }
        let shift = m.trailing_zeros();
        let max = m >> shift;
        (((v & m) >> shift) * 255 / max.max(1)) as u8
    };
    let mut rgba = vec![0u8; w * hh * 4];
    let mut any_alpha = false;
    for y in 0..hh {
        let src_row = if top_down { y } else { hh - 1 - y };
        let row = &dib[pixels_at + src_row * stride..pixels_at + (src_row + 1) * stride];
        for x in 0..w {
            let px: [u8; 4] = match bits {
                1 | 4 | 8 => {
                    let b = usize::from(bits);
                    let bit = x * b;
                    let v = (row[bit / 8] >> (8 - b - bit % 8)) & ((1 << b) - 1) as u8;
                    let c = palette.get(usize::from(v)).copied().unwrap_or([0; 3]);
                    [c[0], c[1], c[2], 255]
                }
                16 => {
                    let v = u32::from(u16::from_le_bytes([row[2 * x], row[2 * x + 1]]));
                    [channel(v, masks[0]), channel(v, masks[1]), channel(v, masks[2]), 255]
                }
                24 => [row[3 * x + 2], row[3 * x + 1], row[3 * x], 255],
                32 => {
                    let v = u32::from_le_bytes([row[4 * x], row[4 * x + 1], row[4 * x + 2], row[4 * x + 3]]);
                    let a = if masks[3] == 0 { 255 } else { channel(v, masks[3]) };
                    any_alpha |= a != 0;
                    [channel(v, masks[0]), channel(v, masks[1]), channel(v, masks[2]), a]
                }
                _ => return Err(format!("{bits} bits per pixel")),
            };
            rgba[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&px);
        }
    }
    let opaque = !any_alpha || rgba.chunks_exact(4).all(|p| p[3] == 255);
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w as u32, hh as u32);
        e.set_depth(png::BitDepth::Eight);
        if ppm.0 > 0 && ppm.1 > 0 {
            e.set_pixel_dims(Some(png::PixelDimensions { xppu: ppm.0, yppu: ppm.1, unit: png::Unit::Meter }));
        }
        let data: Vec<u8> = if opaque {
            e.set_color(png::ColorType::Rgb);
            rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect()
        } else {
            e.set_color(png::ColorType::Rgba);
            rgba
        };
        let mut wr = e.write_header().map_err(|e| e.to_string())?;
        wr.write_image_data(&data).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// A new document of `count` blank pages of `size` (points).
pub fn create_blank(count: usize, size: (f64, f64), out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    if count == 0 {
        return Err(EditError::NoPages);
    }
    let pages = (0..count)
        .map(|_| vec![(b"MediaBox".to_vec(), Obj::nums(&[0.0, 0.0, size.0, size.1])), (b"Resources".to_vec(), Obj::Dict(Vec::new()))])
        .collect();
    write_new(pages, Extras::default(), out, progress)
}

/// How plain text is laid out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextLayout {
    pub page: (f64, f64),
    pub margin: f64,
    pub font: StampFont,
    pub size: f64,
    /// Line height in multiples of the size.
    pub leading: f64,
}

impl Default for TextLayout {
    fn default() -> Self {
        Self { page: paper::A4, margin: 56.0, font: StampFont::default(), size: 11.0, leading: 1.25 }
    }
}

/// Lines of `text` wrapped at `width` (words; a word longer than a line
/// is cut), tabs as four spaces; a form feed starts a new page (`None`).
fn wrap(text: &str, font: &TextFont, size: f64, width: f64) -> Vec<Option<String>> {
    let mut out = Vec::new();
    for (k, page) in text.split('\u{c}').enumerate() {
        if k > 0 {
            out.push(None);
        }
        for raw in page.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
            let raw = raw.replace('\t', "    ");
            let mut line = String::new();
            for word in raw.split_inclusive(' ') {
                if font.width(&format!("{line}{}", word.trim_end()), size) <= width {
                    line.push_str(word);
                    continue;
                }
                if !line.is_empty() {
                    out.push(Some(line.trim_end().to_owned()));
                    line.clear();
                }
                let mut w = word.to_owned();
                while font.width(w.trim_end(), size) > width && w.chars().count() > 1 {
                    let mut cut = String::new();
                    for c in w.chars() {
                        if font.width(&format!("{cut}{c}"), size) > width && !cut.is_empty() {
                            break;
                        }
                        cut.push(c);
                    }
                    w = w[cut.len()..].to_owned();
                    out.push(Some(cut));
                }
                line = w;
            }
            out.push(Some(line.trim_end().to_owned()));
        }
    }
    out
}

/// A new document of plain `text`, paginated. Characters outside the
/// standard fonts are written as "?".
pub fn create_from_text(text: &str, layout: &TextLayout, out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    let mut extras = Extras::default();
    let font = TextFont::new(layout.font, &[text]);
    let fk = font.object(&mut extras);
    let size = layout.size.max(1.0);
    let (w, h) = layout.page;
    let lh = size * layout.leading.max(1.0);
    let (asc, _) = font.metrics(size);
    let per = (((h - 2.0 * layout.margin - asc) / lh).floor() as usize + 1).max(1);
    let lines = wrap(text, &font, size, (w - 2.0 * layout.margin).max(size));
    let mut pages: Vec<Vec<String>> = vec![Vec::new()];
    for l in lines {
        match l {
            None => pages.push(Vec::new()),
            Some(l) => {
                if pages.last().unwrap().len() >= per {
                    pages.push(Vec::new());
                }
                pages.last_mut().unwrap().push(l);
            }
        }
    }
    let dicts = pages
        .iter()
        .map(|lines| {
            let mut c = Vec::new();
            for (i, l) in lines.iter().enumerate() {
                if !l.is_empty() {
                    font.show(&mut c, "F0", size, layout.margin, h - layout.margin - asc - i as f64 * lh, l);
                }
            }
            let k = extras.add(Body::flate(Vec::new(), &c));
            vec![
                (b"MediaBox".to_vec(), Obj::nums(&[0.0, 0.0, w, h])),
                (b"Resources".to_vec(), Obj::Dict(vec![(b"Font".to_vec(), Obj::Dict(vec![(b"F0".to_vec(), Obj::Ref(fk))]))])),
                (b"Contents".to_vec(), Obj::Ref(k)),
            ]
        })
        .collect();
    write_new(dicts, extras, out, progress)
}

/// `doc` with a page for each of `images` after its last page.
pub fn append_images(doc: Doc, images: &[PathBuf], fit: ImageFit, out: &Path, opts: &Options, progress: &Progress) -> Result<Outcome, EditError> {
    crate::legacy(append_images_out(doc, images, fit, out, opts, &crate::Output::default(), progress), out)
}

/// [`append_images`] writing the file as `output` says.
pub fn append_images_out(
    doc: Doc,
    images: &[PathBuf],
    fit: ImageFit,
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<Outcome, crate::ProcessError> {
    if images.is_empty() {
        return Err(EditError::NoPages.into());
    }
    let n = doc.page_count();
    let mut extras = Extras::default();
    let mut plan: Vec<OutPage> = (0..n).map(|page| OutPage { doc: 0, page, rotate: None }).collect();
    for p in images {
        let data = read_image(p)?;
        let dict = image_page(&mut extras, &data, fit).map_err(|reason| EditError::Open { path: p.clone(), reason })?;
        extras.page(plan.len()).synthetic = Some(Synthetic { dict, stands_for: Vec::new() });
        plan.push(OutPage { doc: 0, page: n - 1, rotate: None });
    }
    crate::organize::run_x_out(vec![doc], plan, CatalogFrom::Base(0), extras, out, opts, output, progress)
}

// ------------------------------------------------------------ the writer

/// Numbers of a new file: 1 catalog, 2 page tree, 3 information, pages
/// from 4, then the new objects.
struct Numbers {
    pages: usize,
}

impl Refs for Numbers {
    fn synth(&mut self, k: usize) -> u32 {
        (4 + self.pages + k) as u32
    }
    fn page_attr(&mut self, _: &mut Vec<u8>, _: usize, _: usize, _: &[u8]) -> bool {
        false
    }
}

/// Write a whole new file of `pages` (their dictionaries) and the objects
/// of `extras` (classic cross-reference table), through a temporary file.
fn write_new(pages: Vec<Vec<(Vec<u8>, Obj)>>, mut extras: Extras, out: &Path, progress: &Progress) -> Result<Outcome, EditError> {
    let werr = |error: std::io::Error| EditError::Write { path: out.to_path_buf(), error };
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(werr)?;
    }
    progress.set_total(pages.len());
    let (tmp, file) = temp_file(out).map_err(werr)?;
    let objects = extras.take_objects();
    let n = pages.len();
    let mut r = Numbers { pages: n };
    let result = (|| -> std::io::Result<u64> {
        let mut w = BufWriter::new(file);
        let mut pos: u64 = 0;
        let mut offsets: Vec<u64> = vec![0; 4 + n + objects.len()];
        let put = |w: &mut BufWriter<std::fs::File>, num: usize, body: &[u8], pos: &mut u64, offsets: &mut Vec<u64>| -> std::io::Result<()> {
            offsets[num] = *pos;
            let head = format!("{num} 0 obj\n");
            w.write_all(head.as_bytes())?;
            w.write_all(body)?;
            w.write_all(b"\nendobj\n")?;
            *pos += (head.len() + body.len() + 8) as u64;
            Ok(())
        };
        let header = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n";
        w.write_all(header)?;
        pos += header.len() as u64;
        put(&mut w, 1, b"<< /Type /Catalog /Pages 2 0 R >>", &mut pos, &mut offsets)?;
        let kids: String = (0..n).map(|i| format!("{} 0 R ", 4 + i)).collect();
        put(&mut w, 2, format!("<< /Type /Pages /Kids [{kids}] /Count {n} >>").as_bytes(), &mut pos, &mut offsets)?;
        let mut info = b"<< /Producer (Velor) /CreationDate ".to_vec();
        crate::writer::string(&mut info, crate::now_date().as_bytes());
        info.extend_from_slice(b" /ModDate ");
        crate::writer::string(&mut info, crate::now_date().as_bytes());
        info.extend_from_slice(b" >>");
        put(&mut w, 3, &info, &mut pos, &mut offsets)?;
        for (i, dict) in pages.iter().enumerate() {
            let mut b = b"<< /Type /Page /Parent 2 0 R".to_vec();
            entries(&mut b, dict, &mut r);
            b.extend_from_slice(b" >>");
            put(&mut w, 4 + i, &b, &mut pos, &mut offsets)?;
            if !progress.step() {
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
            }
        }
        for (k, o) in objects.iter().enumerate() {
            let mut b = Vec::new();
            match o {
                Body::Obj(o) => serialize(&mut b, o, &mut r),
                Body::Stream(dict, data) => {
                    b.extend_from_slice(b"<<");
                    entries(&mut b, dict, &mut r);
                    b.extend_from_slice(format!(" /Length {} >>\nstream\n", data.len()).as_bytes());
                    b.extend_from_slice(data);
                    b.extend_from_slice(b"\nendstream");
                }
                Body::Written => b.extend_from_slice(b"null"),
            }
            put(&mut w, 4 + n + k, &b, &mut pos, &mut offsets)?;
        }
        let size = offsets.len();
        let mut x = format!("xref\n0 {size}\n0000000000 65535 f\r\n");
        for o in &offsets[1..] {
            x.push_str(&format!("{o:010} 00000 n\r\n"));
        }
        let id = format!("{:032X}", (pos as u128) << 64 | std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()) as u64 as u128);
        x.push_str(&format!("trailer\n<< /Size {size} /Root 1 0 R /Info 3 0 R /ID [<{id}> <{id}>] >>\nstartxref\n{pos}\n%%EOF\n"));
        w.write_all(x.as_bytes())?;
        pos += x.len() as u64;
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        Ok(pos)
    })();
    match result {
        Ok(bytes) => {
            commit(&tmp, out, false)?;
            Ok(Outcome { files: vec![out.to_path_buf()], pages: n, bytes, decrypted: false, signatures_removed: false })
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(if e.kind() == std::io::ErrorKind::Interrupted { EditError::Cancelled } else { werr(e) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_headers_are_read() {
        // SOI, APP0 JFIF 300 dpi, APP14 Adobe, SOF0 4 components 3x2.
        let mut d = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 16];
        d.extend_from_slice(b"JFIF\0\x01\x02\x01\x01\x2C\x01\x2C\0\0");
        d.extend_from_slice(&[0xFF, 0xEE, 0, 14]);
        d.extend_from_slice(b"Adobe\0\x64\0\0\0\0\x02");
        d.extend_from_slice(&[0xFF, 0xC0, 0, 20, 8, 0, 2, 0, 3, 4]);
        d.extend_from_slice(&[0; 12]);
        let (info, n, adobe) = jpeg_info(&d).unwrap();
        assert_eq!((info.width, info.height, n, adobe), (3, 2, 4, true));
        assert_eq!(info.dpi, Some((300.0, 300.0)));
    }

    fn dib(w: i32, h: i32, bits: u16, compression: u32, extra: &[u8], pixels: &[u8]) -> Vec<u8> {
        let mut d = Vec::new();
        for v in [40u32, w as u32, h as u32] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&bits.to_le_bytes());
        for v in [compression, pixels.len() as u32, 3780, 3780, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(extra);
        d.extend_from_slice(pixels);
        d
    }

    fn png_pixels(png_data: &[u8]) -> (png::ColorType, Vec<u8>, Option<png::PixelDimensions>) {
        let mut r = png::Decoder::new(Cursor::new(png_data)).read_info().unwrap();
        let dims = r.info().pixel_dims;
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let f = r.next_frame(&mut buf).unwrap();
        buf.truncate(f.buffer_size());
        (f.color_type, buf, dims)
    }

    #[test]
    fn clipboard_bitmaps_become_png() {
        // 24 bits, bottom-up: rows padded to 4 bytes; BGR.
        let px = [0, 0, 255, 0, 255, 0, 0, 0, /* bottom row: red, green */ 255, 0, 0, 255, 255, 255, 0, 0 /* top: blue, white */];
        let (ct, data, dims) = png_pixels(&dib_to_png(&dib(2, 2, 24, 0, &[], &px)).unwrap());
        assert_eq!(ct, png::ColorType::Rgb);
        assert_eq!(data, [0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 0]);
        assert_eq!(dims.map(|d| d.xppu), Some(3780));
        // 32 bits, top-down, alpha: kept.
        let px = [10, 20, 30, 128, 1, 2, 3, 255];
        let (ct, data, _) = png_pixels(&dib_to_png(&dib(2, -1, 32, 0, &[], &px)).unwrap());
        assert_eq!(ct, png::ColorType::Rgba);
        assert_eq!(data, [30, 20, 10, 128, 3, 2, 1, 255]);
        // 32 bits with every alpha 0: opaque.
        let px = [10, 20, 30, 0, 1, 2, 3, 0];
        let (ct, data, _) = png_pixels(&dib_to_png(&dib(2, -1, 32, 0, &[], &px)).unwrap());
        assert_eq!((ct, data), (png::ColorType::Rgb, vec![30, 20, 10, 3, 2, 1]));
        // 8 bits with a palette of two colours.
        let pal = [0, 0, 0, 0, 255, 255, 255, 0];
        let mut d = dib(3, 1, 8, 0, &pal, &[1, 0, 1, 0]);
        d[32] = 2; // colours used
        let (_, data, _) = png_pixels(&dib_to_png(&d).unwrap());
        assert_eq!(data, [255, 255, 255, 0, 0, 0, 255, 255, 255]);
        // 16 bits 5-6-5 with masks.
        let masks: Vec<u8> = [0xF800u32, 0x07E0, 0x001F].iter().flat_map(|m| m.to_le_bytes()).collect();
        let (_, data, _) = png_pixels(&dib_to_png(&dib(2, 1, 16, 3, &masks, &[0x00, 0xF8, 0x1F, 0x00])).unwrap());
        assert_eq!(data, [255, 0, 0, 0, 0, 255]);
        assert!(dib_to_png(&dib(2, 2, 24, 1, &[], &[0; 16])).is_err(), "RLE is refused");
        assert!(dib_to_png(&[1, 2, 3]).is_err());
        // A document of it.
        let out = std::env::temp_dir().join(format!("pdfrust-clip-{}.pdf", std::process::id()));
        let img = dib_to_png(&dib(2, 2, 24, 0, &[], &[0; 16])).unwrap();
        let o = create_from_image_data(&[img], ImageFit::Dpi(96.0), &out, &Progress::new()).unwrap();
        assert_eq!(o.pages, 1);
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn text_wraps_at_words() {
        let f = TextFont::new(StampFont::default(), &["aaa bbb ccc"]);
        let w = f.width("aaa bbb", 10.0) + 0.1;
        let lines: Vec<Option<String>> = wrap("aaa bbb ccc\u{c}x", &f, 10.0, w);
        assert_eq!(lines, [Some("aaa bbb".into()), Some("ccc".into()), None, Some("x".into())]);
    }
}
