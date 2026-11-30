//! The appearance of a visible signature: one normal appearance stream
//! (`/AP /N`, no deprecated n0..n4 layers) with the signer's name, the date,
//! the reason and the location under caller-supplied (localized) labels,
//! and an optional image of a handwritten signature (PNG or JPEG).
//!
//! Text goes through pdfrust-annot's font service (`pdfrust_annot::fonts`),
//! one font for the regular lines and one for the signer's name (bold):
//! WinAnsi text uses the standard fonts Helvetica and Helvetica-Bold (not
//! embedded, `WinAnsiEncoding`; Š š Ž ž are WinAnsi); other text (Č ć Đ,
//! Cyrillic, Greek, CJK, ...) a subset of a system TrueType font (Arial,
//! Segoe UI, ...) embedded as a `Type0` / `Identity-H` font with `/W` and
//! `/ToUnicode`, so it shows and copies right in every viewer. Without a
//! system font with those characters, Helvetica with the extra Latin glyphs
//! it has (č ć đ ł ...) through `/Differences`; only what is left is shown
//! as '?'.

use pdfrust_annot::fonts::{FontFamily, FontStyle, TextFont};
use pdfrust_annot::obj::Obj as AObj;

use super::{deflate, flate_stream, Dict, Id, Obj, PageInfo, Update};
use crate::signer::SignError;

/// What a visible signature shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    /// The text lines only.
    #[default]
    TextOnly,
    /// The image only (text if there is no image).
    ImageOnly,
    /// The image beside (or above, in a tall box) the text.
    ImageAndText,
}

/// The labels in front of the values (caller-supplied, localized).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Labels {
    /// Above the signer's name, e.g. "Digitalno potpisao".
    pub signed_by: String,
    /// Before the date, e.g. "Datum:".
    pub date: String,
    pub reason: String,
    pub location: String,
}

impl Default for Labels {
    fn default() -> Self {
        Labels { signed_by: "Digitally signed by".into(), date: "Date:".into(), reason: "Reason:".into(), location: "Location:".into() }
    }
}

/// A visible signature.
#[derive(Debug, Clone, PartialEq)]
pub struct VisibleSignature {
    /// Page index (0-based), for a new field.
    pub page: usize,
    /// `[x0 y0 x1 y1]` in the page's default user space (points, unrotated
    /// page), for a new field. An existing field keeps its own rectangle.
    pub rect: [f64; 4],
    pub layout: Layout,
    /// PNG or JPEG bytes.
    pub image: Option<Vec<u8>>,
    pub labels: Labels,
    pub show_label: bool,
    pub show_name: bool,
    pub show_date: bool,
    pub show_reason: bool,
    pub show_location: bool,
    /// The name shown; default: the certificate's common name.
    pub name: Option<String>,
    /// The date as shown; default: the signing time in the computer's time
    /// zone, "2026-11-22 10:00:00 +01:00".
    pub date_text: Option<String>,
}

impl Default for VisibleSignature {
    fn default() -> Self {
        VisibleSignature {
            page: 0,
            rect: [0.0; 4],
            layout: Layout::TextOnly,
            image: None,
            labels: Labels::default(),
            show_label: true,
            show_name: true,
            show_date: true,
            show_reason: true,
            show_location: true,
            name: None,
            date_text: None,
        }
    }
}

/// The values the text shows.
pub(crate) struct Texts {
    pub name: String,
    pub date: String,
    pub reason: Option<String>,
    pub location: Option<String>,
}

// ------------------------------------------------------------ fonts

/// The two fonts of the text: regular (`F1`) and bold (`F2`).
struct Fonts {
    regular: TextFont,
    bold: TextFont,
}

impl Fonts {
    fn for_lines(lines: &[Line]) -> Fonts {
        let of = |bold: bool| {
            let texts: Vec<&str> = lines.iter().filter(|l| l.bold == bold).map(|l| l.text.as_str()).collect();
            TextFont::for_texts(&texts, FontStyle { family: FontFamily::Helvetica, bold, italic: false })
        };
        Fonts { regular: of(false), bold: of(true) }
    }

    fn get(&self, bold: bool) -> &TextFont {
        if bold { &self.bold } else { &self.regular }
    }

    /// Width of `s` at size 1.
    fn measure(&self, s: &str, bold: bool) -> f64 {
        self.get(bold).measure(s) / 1000.0
    }
}

/// Whether every character of `texts` can be shown (none becomes '?'):
/// with an embedded system font, any script the system has a font for.
pub(crate) fn shows_all(texts: &[&str]) -> bool {
    let f = TextFont::for_texts(texts, FontStyle::default());
    texts.iter().all(|t| f.shows_all(t))
}

/// The font object of `f` for the update.
fn font(upd: &mut Update, f: &TextFont) -> Id {
    let dict = f.font_object(&mut |o| upd.add(from_annot(o)));
    upd.add(from_annot(dict))
}

/// pdfrust-annot's object model as this one (the same shape; references
/// are the update's own identifiers).
fn from_annot(o: AObj) -> Obj {
    match o {
        AObj::Null => Obj::Null,
        AObj::Bool(b) => Obj::Bool(b),
        AObj::Int(i) => Obj::Int(i),
        AObj::Real(r) => Obj::Real(r),
        AObj::Str(s) => Obj::Str(s),
        AObj::Name(n) => Obj::Name(n),
        AObj::Array(a) => Obj::Array(a.into_iter().map(from_annot).collect()),
        AObj::Dict(d) => Obj::Dict(dict_of(d)),
        AObj::Ref(n, g) => Obj::Ref(n, g),
        AObj::Stream(d, data) => Obj::Stream(dict_of(d), data),
    }
}

fn dict_of(d: pdfrust_annot::obj::Dict) -> Dict {
    Dict(d.0.into_iter().map(|(k, v)| (k, from_annot(v))).collect())
}

// ------------------------------------------------------------ images

/// An image XObject (and its soft mask) for PNG or JPEG bytes; returns the
/// image's identifier and its (width, height) in pixels.
pub(crate) fn image(upd: &mut Update, bytes: &[u8]) -> Result<(Id, u32, u32), SignError> {
    if bytes.starts_with(&[0xff, 0xd8]) {
        let (w, h, comps, adobe) = jpeg_info(bytes).ok_or_else(|| SignError::Options("the signature image is not a JPEG that can be read".into()))?;
        let cs = match comps {
            1 => "DeviceGray",
            3 => "DeviceRGB",
            4 => "DeviceCMYK",
            _ => return Err(SignError::Options("the signature image has an unsupported number of colour components".into())),
        };
        let mut d = Dict::new()
            .with("Type", Obj::name("XObject"))
            .with("Subtype", Obj::name("Image"))
            .with("Width", Obj::Int(w as i64))
            .with("Height", Obj::Int(h as i64))
            .with("ColorSpace", Obj::name(cs))
            .with("BitsPerComponent", Obj::Int(8))
            .with("Filter", Obj::name("DCTDecode"));
        if comps == 4 && adobe {
            d.set("Decode", Obj::nums(&[1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0]));
        }
        let id = upd.add(Obj::Stream(d, bytes.to_vec()));
        return Ok((id, w, h));
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
        dec.set_transformations(png::Transformations::normalize_to_color8());
        let bad = |e: png::DecodingError| SignError::Options(format!("the signature image cannot be read ({e})"));
        let mut reader = dec.read_info().map_err(bad)?;
        let (w, h) = (reader.info().width, reader.info().height);
        if w == 0 || h == 0 || (w as u64) * (h as u64) > 40_000_000 {
            return Err(SignError::Options("the signature image is too large".into()));
        }
        let size = reader.output_buffer_size().ok_or_else(|| SignError::Options("the signature image is too large".into()))?;
        let mut buf = vec![0u8; size];
        let info = reader.next_frame(&mut buf).map_err(bad)?;
        let (color, depth) = reader.output_color_type();
        if depth != png::BitDepth::Eight {
            return Err(SignError::Options("the signature image has an unsupported bit depth".into()));
        }
        let channels = color.samples();
        let line = info.line_size;
        let (cs, ncolor) = match color {
            png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha => ("DeviceGray", 1usize),
            png::ColorType::Rgb | png::ColorType::Rgba => ("DeviceRGB", 3usize),
            png::ColorType::Indexed => return Err(SignError::Options("the signature image cannot be read (palette)".into())),
        };
        let mut pixels = Vec::with_capacity(w as usize * h as usize * ncolor);
        let mut alpha = Vec::new();
        let has_alpha = channels == ncolor + 1;
        for row in buf.chunks(line).take(h as usize) {
            for px in row.chunks(channels).take(w as usize) {
                pixels.extend_from_slice(&px[..ncolor]);
                if has_alpha {
                    alpha.push(px[ncolor]);
                }
            }
        }
        let base = |cs: &str| {
            Dict::new()
                .with("Type", Obj::name("XObject"))
                .with("Subtype", Obj::name("Image"))
                .with("Width", Obj::Int(w as i64))
                .with("Height", Obj::Int(h as i64))
                .with("ColorSpace", Obj::name(cs))
                .with("BitsPerComponent", Obj::Int(8))
        };
        let mut d = base(cs);
        if has_alpha && alpha.iter().any(|&a| a != 255) {
            let mask = upd.add(flate_stream(base("DeviceGray"), &alpha));
            d.set("SMask", Obj::r(mask));
        }
        let id = upd.add(flate_stream(d, &pixels));
        return Ok((id, w, h));
    }
    Err(SignError::Options("the signature image must be PNG or JPEG".into()))
}

/// (width, height, components, Adobe APP14 marker) of a baseline or
/// progressive JPEG.
fn jpeg_info(b: &[u8]) -> Option<(u32, u32, u8, bool)> {
    let mut i = 2;
    let mut adobe = false;
    while i + 4 <= b.len() {
        if b[i] != 0xff {
            i += 1;
            continue;
        }
        let m = b[i + 1];
        if m == 0xff {
            i += 1;
            continue;
        }
        if m == 0xd8 || (0xd0..=0xd7).contains(&m) || m == 0x01 {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if len < 2 {
            return None;
        }
        if m == 0xee && b.get(i + 4..i + 9) == Some(b"Adobe") {
            adobe = true;
        }
        if matches!(m, 0xc0..=0xcf) && !matches!(m, 0xc4 | 0xc8 | 0xcc) {
            let s = b.get(i + 4..i + 10)?;
            let h = u16::from_be_bytes([s[1], s[2]]) as u32;
            let w = u16::from_be_bytes([s[3], s[4]]) as u32;
            return (w > 0 && h > 0).then_some((w, h, s[5], adobe));
        }
        if m == 0xda || m == 0xd9 {
            return None;
        }
        i += 2 + len;
    }
    None
}

// ------------------------------------------------------------ layout

/// A text line: the text, bold, relative size.
struct Line {
    text: String,
    bold: bool,
    scale: f64,
}

/// Break `line` into lines no wider than `width` at size `size`; `None` if
/// a word alone is wider.
fn wrap(fonts: &Fonts, line: &Line, size: f64, width: f64) -> Option<Vec<String>> {
    let s = size * line.scale;
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in line.text.split_whitespace() {
        if fonts.measure(word, line.bold) * s > width {
            return None;
        }
        let candidate = if cur.is_empty() { word.to_owned() } else { format!("{cur} {word}") };
        if fonts.measure(&candidate, line.bold) * s <= width {
            cur = candidate;
        } else {
            out.push(std::mem::take(&mut cur));
            cur = word.to_owned();
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

const LEADING: f64 = 1.18;

/// The largest size (up to `max`) at which `lines` fit `w` x `h`, and the
/// wrapped lines.
fn fit(fonts: &Fonts, lines: &[Line], w: f64, h: f64, max: f64) -> (f64, Vec<Vec<String>>) {
    let try_size = |size: f64| -> Option<Vec<Vec<String>>> {
        let wrapped: Vec<Vec<String>> = lines.iter().map(|l| wrap(fonts, l, size, w)).collect::<Option<_>>()?;
        let height: f64 = lines.iter().zip(&wrapped).map(|(l, v)| v.len() as f64 * l.scale * size * LEADING).sum();
        (height <= h).then_some(wrapped)
    };
    let (mut lo, mut hi) = (0.5f64, max.max(0.5));
    let mut best = None;
    if let Some(v) = try_size(hi) {
        return (hi, v);
    }
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        match try_size(mid) {
            Some(v) => {
                best = Some((mid, v));
                lo = mid;
            }
            None => hi = mid,
        }
    }
    best.unwrap_or_else(|| (0.5, lines.iter().map(|l| vec![l.text.clone()]).collect()))
}

/// Build the normal appearance of the widget at `rect` on `page`. Returns
/// the appearance stream's identifier.
pub(crate) fn build(upd: &mut Update, rect: [f64; 4], page: &PageInfo, vis: &VisibleSignature, texts: &Texts) -> Result<Id, SignError> {
    let (w, h) = (rect[2] - rect[0], rect[3] - rect[1]);
    // Drawn upright on a rotated page: the box is turned with it.
    let (bw, bh) = if page.rotate % 180 == 90 { (h, w) } else { (w, h) };
    let matrix: [f64; 6] = match page.rotate {
        90 => [0.0, 1.0, -1.0, 0.0, 0.0, 0.0],
        180 => [-1.0, 0.0, 0.0, -1.0, 0.0, 0.0],
        270 => [0.0, -1.0, 1.0, 0.0, 0.0, 0.0],
        _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };

    let mut lines = Vec::new();
    if vis.show_label && !vis.labels.signed_by.trim().is_empty() {
        lines.push(Line { text: vis.labels.signed_by.clone(), bold: false, scale: 0.8 });
    }
    if vis.show_name && !texts.name.trim().is_empty() {
        lines.push(Line { text: texts.name.clone(), bold: true, scale: 1.3 });
    }
    let labelled = |label: &str, value: &str| if label.trim().is_empty() { value.to_owned() } else { format!("{} {value}", label.trim_end()) };
    if vis.show_date && !texts.date.is_empty() {
        lines.push(Line { text: labelled(&vis.labels.date, &texts.date), bold: false, scale: 0.8 });
    }
    if vis.show_reason {
        if let Some(r) = texts.reason.as_deref().filter(|r| !r.trim().is_empty()) {
            lines.push(Line { text: labelled(&vis.labels.reason, r), bold: false, scale: 0.8 });
        }
    }
    if vis.show_location {
        if let Some(r) = texts.location.as_deref().filter(|r| !r.trim().is_empty()) {
            lines.push(Line { text: labelled(&vis.labels.location, r), bold: false, scale: 0.8 });
        }
    }

    let img = match (&vis.image, vis.layout) {
        (Some(bytes), Layout::ImageOnly | Layout::ImageAndText) => Some(image(upd, bytes)?),
        _ => None,
    };
    let show_text = !lines.is_empty() && (img.is_none() || vis.layout == Layout::ImageAndText);
    // Areas: [x, y, w, h].
    let (img_area, text_area) = match (&img, show_text) {
        (Some(_), true) if bw >= bh => ([0.0, 0.0, bw * 0.4, bh], [bw * 0.4, 0.0, bw * 0.6, bh]),
        (Some(_), true) => ([0.0, bh * 0.5, bw, bh * 0.5], [0.0, 0.0, bw, bh * 0.5]),
        (Some(_), false) => ([0.0, 0.0, bw, bh], [0.0; 4]),
        (None, _) => ([0.0; 4], [0.0, 0.0, bw, bh]),
    };

    let mut content = String::new();
    content.push_str(&format!("q 0 0 {} {} re W n\n", num(bw), num(bh)));
    let mut xobjects = Dict::new();
    if let Some((id, iw, ih)) = img {
        let pad = img_area[2].min(img_area[3]) * 0.04;
        let (aw, ah) = ((img_area[2] - 2.0 * pad).max(0.0), (img_area[3] - 2.0 * pad).max(0.0));
        let scale = (aw / iw as f64).min(ah / ih as f64);
        let (dw, dh) = (iw as f64 * scale, ih as f64 * scale);
        let x = img_area[0] + pad + (aw - dw) / 2.0;
        let y = img_area[1] + pad + (ah - dh) / 2.0;
        content.push_str(&format!("q {} 0 0 {} {} {} cm /Im1 Do Q\n", num(dw), num(dh), num(x), num(y)));
        xobjects.set("Im1", Obj::r(id));
    }
    let mut font_res = Dict::new();
    if show_text {
        let pad = (text_area[2].min(text_area[3]) * 0.06).min(4.0);
        let (aw, ah) = ((text_area[2] - 2.0 * pad).max(1.0), (text_area[3] - 2.0 * pad).max(1.0));
        let fonts = Fonts::for_lines(&lines);
        // A little room for the viewer's substitutes of the standard fonts.
        let (size, wrapped) = fit(&fonts, &lines, aw * 0.97, ah, 14.0);
        let total: f64 = lines.iter().zip(&wrapped).map(|(l, v)| v.len() as f64 * l.scale * size * LEADING).sum();
        let mut y = text_area[1] + pad + (ah + total) / 2.0;
        content.push_str("BT 0 g\n");
        for (l, parts) in lines.iter().zip(&wrapped) {
            let s = l.scale * size;
            for part in parts {
                y -= s * LEADING;
                let baseline = y + s * (LEADING - 1.0) / 2.0 + s * 0.22;
                content.push_str(&format!(
                    "/{} {} Tf 1 0 0 1 {} {} Tm {} Tj\n",
                    if l.bold { "F2" } else { "F1" },
                    num(s),
                    num(text_area[0] + pad),
                    num(baseline),
                    fonts.get(l.bold).encode(part).hex()
                ));
            }
        }
        content.push_str("ET\n");
        if lines.iter().any(|l| !l.bold) {
            font_res.set("F1", Obj::r(font(upd, &fonts.regular)));
        }
        if lines.iter().any(|l| l.bold) {
            font_res.set("F2", Obj::r(font(upd, &fonts.bold)));
        }
    }
    content.push_str("Q\n");

    let mut resources = Dict::new();
    if !font_res.0.is_empty() {
        resources.set("Font", Obj::Dict(font_res));
    }
    if !xobjects.0.is_empty() {
        resources.set("XObject", Obj::Dict(xobjects));
    }
    let d = Dict::new()
        .with("Type", Obj::name("XObject"))
        .with("Subtype", Obj::name("Form"))
        .with("BBox", Obj::nums(&[0.0, 0.0, bw, bh]))
        .with("Matrix", Obj::nums(&matrix))
        .with("Resources", Obj::Dict(resources))
        .with("Filter", Obj::name("FlateDecode"));
    Ok(upd.add(Obj::Stream(d, deflate(content.as_bytes()))))
}

fn num(v: f64) -> String {
    let r = (v * 1000.0).round() / 1000.0;
    let mut s = Vec::new();
    super::write_real(&mut s, r);
    String::from_utf8(s).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn croatian_letters_show() {
        assert!(shows_all(&["ČčĆćĐđŠšŽž"]), "with an embedded font or the standard font's extra glyphs");
        let f = Fonts::for_lines(&[Line { text: "Hello".into(), bold: false, scale: 1.0 }]);
        assert!((f.measure("Hello", false) - 2.278).abs() < 1e-9, "WinAnsi: Helvetica's widths");
        assert_eq!(f.regular.encode("Hi").hex(), "<4869>");
    }

    #[test]
    fn text_fits() {
        let lines = vec![
            Line { text: "Digitalno potpisao".into(), bold: false, scale: 0.8 },
            Line { text: "Ivana Horvat".into(), bold: true, scale: 1.3 },
            Line { text: "Razlog: odobravam sadržaj ovog ugovora o suradnji".into(), bold: false, scale: 0.8 },
        ];
        let fonts = Fonts::for_lines(&lines);
        let (size, wrapped) = fit(&fonts, &lines, 150.0, 50.0, 14.0);
        assert!(size > 3.0 && size <= 14.0, "{size}");
        for (l, v) in lines.iter().zip(&wrapped) {
            for p in v {
                assert!(fonts.measure(p, l.bold) * size * l.scale <= 150.0);
            }
        }
    }

    #[test]
    fn jpeg_header() {
        // SOI, APP0 (len 4), SOF0 for 3x2, 3 components.
        let b = [0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 17, 8, 0, 2, 0, 3, 3];
        assert_eq!(jpeg_info(&b), Some((3, 2, 3, false)));
    }
}
