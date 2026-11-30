//! Stamps: the standard named stamps drawn as vector appearances (with a
//! label in the caller's language), dynamic stamps (date, time, user name
//! in the appearance), image stamps (PNG with transparency as an image
//! with a soft mask, JPEG passed through as `DCTDecode`), stamps made of
//! the first page of another PDF (imported as a form XObject), and
//! signature images for Fill & Sign (drawn ink or an image, kept as a
//! reusable blob).

use std::sync::Arc;

use pdfrust_core::kurbo::{Affine, Point, Rect};

use crate::draw::Pen;
use crate::font::{Family, StdFont};
use crate::model::{color_obj, page_rotation, Annotation, Built, Rd, Shape};
use crate::obj::{Dict, Id, Obj};
use crate::objcopy::{collect, full_object};
use crate::session::{EditSession, PageGeo};
use crate::shapes::TextFont;

/// The standard stamps (`/Name` of a stamp, Table 184).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StampName {
    Approved,
    Draft,
    Confidential,
    Final,
    NotApproved,
    Expired,
    ForComment,
    ForPublicRelease,
    NotForPublicRelease,
    Experimental,
    AsIs,
    Sold,
    Departmental,
    TopSecret,
}

impl StampName {
    pub const ALL: [StampName; 14] = [
        StampName::Approved,
        StampName::Draft,
        StampName::Confidential,
        StampName::Final,
        StampName::NotApproved,
        StampName::Expired,
        StampName::ForComment,
        StampName::ForPublicRelease,
        StampName::NotForPublicRelease,
        StampName::Experimental,
        StampName::AsIs,
        StampName::Sold,
        StampName::Departmental,
        StampName::TopSecret,
    ];

    /// The name written as `/Name`.
    pub fn name(self) -> &'static str {
        match self {
            StampName::Approved => "Approved",
            StampName::Draft => "Draft",
            StampName::Confidential => "Confidential",
            StampName::Final => "Final",
            StampName::NotApproved => "NotApproved",
            StampName::Expired => "Expired",
            StampName::ForComment => "ForComment",
            StampName::ForPublicRelease => "ForPublicRelease",
            StampName::NotForPublicRelease => "NotForPublicRelease",
            StampName::Experimental => "Experimental",
            StampName::AsIs => "AsIs",
            StampName::Sold => "Sold",
            StampName::Departmental => "Departmental",
            StampName::TopSecret => "TopSecret",
        }
    }

    pub fn from_name(n: &str) -> Option<StampName> {
        StampName::ALL.into_iter().find(|s| s.name() == n)
    }

    /// The English label.
    pub fn label(self) -> &'static str {
        match self {
            StampName::Approved => "Approved",
            StampName::Draft => "Draft",
            StampName::Confidential => "Confidential",
            StampName::Final => "Final",
            StampName::NotApproved => "Not Approved",
            StampName::Expired => "Expired",
            StampName::ForComment => "For Comment",
            StampName::ForPublicRelease => "For Public Release",
            StampName::NotForPublicRelease => "Not For Public Release",
            StampName::Experimental => "Experimental",
            StampName::AsIs => "As Is",
            StampName::Sold => "Sold",
            StampName::Departmental => "Departmental",
            StampName::TopSecret => "Top Secret",
        }
    }

    /// The colour it is drawn in: green for approval, red for refusal and
    /// secrecy, blue otherwise.
    pub fn color(self) -> [f32; 3] {
        match self {
            StampName::Approved | StampName::Final | StampName::ForPublicRelease => [0.13, 0.55, 0.13],
            StampName::NotApproved | StampName::Confidential | StampName::Expired | StampName::NotForPublicRelease | StampName::TopSecret => {
                [0.8, 0.1, 0.1]
            }
            _ => [0.12, 0.3, 0.75],
        }
    }
}

/// What a vector stamp made here shows (kept in the annotation as
/// `/PdfrustStamp`, so that it can be drawn again after a change).
#[derive(Debug, Clone, PartialEq)]
pub struct StampLook {
    pub label: String,
    /// The second line (dynamic stamps: user, date and time).
    pub sub: Option<String>,
}

pub(crate) fn read_look(r: &Rd<'_>) -> Option<StampLook> {
    let d = r.dict("PdfrustStamp")?;
    let lr = Rd { s: r.s, d: &d };
    Some(StampLook { label: lr.text("Label").unwrap_or_default(), sub: lr.text("Sub") })
}

/// Language of the date in a dynamic stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DateStyle {
    /// `22.11.2026. 14:05`
    Croatian,
    /// `Nov 22, 2026 2:05 PM`
    English,
    /// `2026-11-22 14:05`
    Iso,
}

/// A local date and time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StampTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

impl StampTime {
    /// From a Unix time and the local offset from UTC in minutes.
    pub fn from_unix(secs: i64, offset_minutes: i32) -> Self {
        let t = secs + offset_minutes as i64 * 60;
        let days = t.div_euclid(86_400);
        let rem = t.rem_euclid(86_400);
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        StampTime { year: y as i32, month: m as u32, day: d as u32, hour: (rem / 3600) as u32, minute: (rem / 60 % 60) as u32 }
    }

    /// Now, with the local offset from UTC in minutes.
    pub fn now(offset_minutes: i32) -> Self {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
        Self::from_unix(secs, offset_minutes)
    }

    pub fn format(&self, style: DateStyle) -> String {
        match style {
            DateStyle::Croatian => format!("{}.{}.{}. {:02}:{:02}", self.day, self.month, self.year, self.hour, self.minute),
            DateStyle::Iso => format!("{:04}-{:02}-{:02} {:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute),
            DateStyle::English => {
                const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
                let (h, pm) = (self.hour % 12, self.hour >= 12);
                format!(
                    "{} {}, {} {}:{:02} {}",
                    M[(self.month.clamp(1, 12) - 1) as usize],
                    self.day,
                    self.year,
                    if h == 0 { 12 } else { h },
                    self.minute,
                    if pm { "PM" } else { "AM" }
                )
            }
        }
    }
}

/// The second line of a dynamic stamp: `user, date time`.
pub fn dynamic_text(user: &str, time: &StampTime, style: DateStyle) -> String {
    let t = time.format(style);
    if user.trim().is_empty() {
        t
    } else {
        format!("{user}, {t}")
    }
}

/// A new vector stamp ([`EditSession::add_stamp`]).
#[derive(Debug, Clone, PartialEq)]
pub struct StampSpec {
    pub page: usize,
    /// The box as shown (page space). Zero width or height: the size is
    /// chosen from the text around the box's centre.
    pub rect: Rect,
    pub name: StampName,
    /// The label (e.g. "Odobreno"); `None`: the English label.
    pub label: Option<String>,
    /// A second line (see [`dynamic_text`]).
    pub sub: Option<String>,
    /// `None`: the stamp's own colour.
    pub color: Option<[f32; 3]>,
    pub opacity: f32,
    /// Degrees, counter-clockwise as shown.
    pub rotation: f64,
}

impl StampSpec {
    pub fn new(page: usize, at: Point, name: StampName) -> Self {
        StampSpec { page, rect: Rect::new(at.x, at.y, at.x, at.y), name, label: None, sub: None, color: None, opacity: 1.0, rotation: 0.0 }
    }

    /// A dynamic stamp: the label and `user, date time` below it.
    pub fn dynamic(page: usize, at: Point, name: StampName, user: &str, time: &StampTime, style: DateStyle) -> Self {
        StampSpec { sub: Some(dynamic_text(user, time, style)), ..Self::new(page, at, name) }
    }
}

fn bold() -> StdFont {
    StdFont { family: Family::Helvetica, bold: true, italic: false }
}

/// A rounded rectangle.
fn round_rect(p: &mut Pen, r: Rect, radius: f64) {
    let rr = radius.min(r.width() * 0.5).min(r.height() * 0.5).max(0.0);
    const K: f64 = 0.552_284_749_830_793_6;
    let k = rr * (1.0 - K);
    p.move_to(Point::new(r.x0 + rr, r.y0));
    p.line_to(Point::new(r.x1 - rr, r.y0));
    p.curve_to(Point::new(r.x1 - k, r.y0), Point::new(r.x1, r.y0 + k), Point::new(r.x1, r.y0 + rr));
    p.line_to(Point::new(r.x1, r.y1 - rr));
    p.curve_to(Point::new(r.x1, r.y1 - k), Point::new(r.x1 - k, r.y1), Point::new(r.x1 - rr, r.y1));
    p.line_to(Point::new(r.x0 + rr, r.y1));
    p.curve_to(Point::new(r.x0 + k, r.y1), Point::new(r.x0, r.y1 - k), Point::new(r.x0, r.y1 - rr));
    p.line_to(Point::new(r.x0, r.y0 + rr));
    p.curve_to(Point::new(r.x0, r.y0 + k), Point::new(r.x0 + k, r.y0), Point::new(r.x0 + rr, r.y0));
    p.close();
}

/// The size (page space) a stamp's text wants at a height of 40 points.
fn natural_size(label: &str, sub: Option<&str>) -> (f64, f64) {
    let h = if sub.is_some() { 48.0 } else { 40.0 };
    let f = TextFont::new(&[label, sub.unwrap_or("")], bold());
    let size = h * 0.5;
    let w = f.width(label, size).max(sub.map_or(0.0, |s| f.width(s, size * 0.42))) + h * 0.8;
    (w.max(h * 2.0), h)
}

/// The box (page space) of a stamp of size `(w, h)` centred on `c`.
fn centred(c: Point, (w, h): (f64, f64)) -> Rect {
    Rect::new(c.x - w * 0.5, c.y - h * 0.5, c.x + w * 0.5, c.y + h * 0.5)
}

/// The stamp's own frame (local `w` x `h`, x along the text) to user space,
/// the `/Rect`, and the matrix.
fn stamp_frame(geo: &PageGeo, inner: Rect, rotation: f64) -> (f64, f64, Affine, Rect, f64) {
    let total = (page_rotation(geo) + rotation).rem_euclid(360.0);
    let (w, h) = (inner.width() / geo.unit, inner.height() / geo.unit);
    let c = geo.to_user(inner.center());
    let rot = Affine::rotate(total.to_radians());
    let tb = rot.transform_rect_bbox(Rect::new(0.0, 0.0, w, h));
    let rect = Rect::new(c.x - tb.width() * 0.5, c.y - tb.height() * 0.5, c.x + tb.width() * 0.5, c.y + tb.height() * 0.5);
    (w, h, rot, rect, total)
}

pub(crate) fn ap_vector_stamp(s: &mut EditSession, a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let Shape::Box { inner } = a.shape else { return Err("no box".into()) };
    let look = a.stamp.clone().ok_or("not a stamp made here")?;
    let color = a.color.unwrap_or([0.12, 0.3, 0.75]);
    let (w, h, rot, rect, total) = stamp_frame(geo, inner, a.rotation);
    let label = look.label.to_uppercase();
    let mut font = TextFont::new(&[label.as_str(), look.sub.as_deref().unwrap_or("")], bold());
    let bw = (h * 0.06).max(1.0);
    let mut p = Pen::new();
    // A light fill, a double border.
    p.save().gs("GSf").rgb(color, false);
    round_rect(&mut p, Rect::new(bw * 0.5, bw * 0.5, w - bw * 0.5, h - bw * 0.5), h * 0.18);
    p.fill().restore();
    p.rgb(color, true).width(bw);
    round_rect(&mut p, Rect::new(bw * 0.5, bw * 0.5, w - bw * 0.5, h - bw * 0.5), h * 0.18);
    p.stroke();
    let inset = bw * 2.2;
    p.width(bw * 0.45);
    round_rect(&mut p, Rect::new(inset, inset, w - inset, h - inset), (h * 0.18 - inset * 0.6).max(0.0));
    p.stroke();
    // The text, fitted.
    let avail_w = (w - h * 0.5).max(1.0);
    let (label_h, sub_h) = if look.sub.is_some() { (h * 0.46, h * 0.2) } else { (h * 0.58, 0.0) };
    let unit_w = font.width(&label, 1.0).max(1e-6);
    let size = (label_h / 0.72).min(avail_w / unit_w);
    let (asc, _) = font.metrics(size);
    let lw = font.width(&label, size);
    let label_y = if look.sub.is_some() { h * 0.42 } else { (h - asc) * 0.5 };
    font.show(&mut p, &label, Affine::translate(((w - lw) * 0.5, label_y)), size, color);
    if let Some(sub) = &look.sub {
        let unit_sw = font.width(sub, 1.0).max(1e-6);
        let ss = (sub_h / 0.72).min(avail_w / unit_sw);
        let sw = font.width(sub, ss);
        font.show(&mut p, sub, Affine::translate(((w - sw) * 0.5, h * 0.17)), ss, color);
    }
    let mut resources = font.resources(s);
    let gs = Dict::new().with("Type", Obj::name("ExtGState")).with("ca", Obj::num(0.12));
    resources.set("ExtGState", Obj::Dict(Dict::new().with("GSf", Obj::Dict(gs))));
    let mut b = Built::new(p.s, Rect::new(0.0, 0.0, w, h), rect, a.opacity);
    if total != 0.0 {
        b.matrix = Some(rot);
    }
    b.resources = resources;
    b.extra.push(("Rotate".into(), Obj::num(total.round())));
    Ok(b)
}

// ----------------------------------------------------------------- images

/// An image ready to be an XObject.
struct Img {
    w: u32,
    h: u32,
    dict: Dict,
    data: Vec<u8>,
    /// The soft mask (8-bit alpha), Flate-compressed.
    alpha: Option<Vec<u8>>,
}

fn decode_png(bytes: &[u8]) -> Result<Img, String> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().map_err(|e| format!("the PNG image cannot be read: {e}"))?;
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or("the PNG image is too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("the PNG image cannot be read: {e}"))?;
    let (w, h) = (info.width, info.height);
    let px = (w as usize) * (h as usize);
    let line = info.line_size;
    let mut color = Vec::with_capacity(px * 3);
    let mut alpha = Vec::with_capacity(px);
    let (comps, has_alpha, gray) = match info.color_type {
        png::ColorType::Grayscale => (1, false, true),
        png::ColorType::GrayscaleAlpha => (2, true, true),
        png::ColorType::Rgb => (3, false, false),
        png::ColorType::Rgba => (4, true, false),
        png::ColorType::Indexed => return Err("the PNG palette was not expanded".into()),
    };
    for y in 0..h as usize {
        let row = &buf[y * line..y * line + w as usize * comps];
        for px in row.chunks_exact(comps) {
            let n = if has_alpha { comps - 1 } else { comps };
            color.extend_from_slice(&px[..n]);
            if has_alpha {
                alpha.push(px[comps - 1]);
            }
        }
    }
    let alpha = (has_alpha && alpha.iter().any(|&a| a != 255)).then_some(alpha);
    let dict = Dict::new()
        .with("Type", Obj::name("XObject"))
        .with("Subtype", Obj::name("Image"))
        .with("Width", Obj::Int(w as i64))
        .with("Height", Obj::Int(h as i64))
        .with("ColorSpace", Obj::name(if gray { "DeviceGray" } else { "DeviceRGB" }))
        .with("BitsPerComponent", Obj::Int(8));
    Ok(Img { w, h, dict, data: color, alpha })
}

/// Width, height and components of a JPEG (from its frame header).
fn jpeg_header(b: &[u8]) -> Option<(u32, u32, u8, bool)> {
    if b.len() < 4 || b[0] != 0xff || b[1] != 0xd8 {
        return None;
    }
    let mut i = 2;
    let mut adobe = false;
    while i + 4 <= b.len() {
        if b[i] != 0xff {
            return None;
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
        if m == 0xee && b.get(i + 4..i + 9) == Some(b"Adobe") {
            adobe = true;
        }
        // Start of frame (baseline, extended, progressive, lossless...).
        if matches!(m, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let s = b.get(i + 4..i + 10)?;
            let h = u16::from_be_bytes([s[1], s[2]]) as u32;
            let w = u16::from_be_bytes([s[3], s[4]]) as u32;
            return Some((w, h, s[5], adobe));
        }
        if m == 0xda {
            return None;
        }
        i += 2 + len;
    }
    None
}

fn image_of(bytes: &[u8]) -> Result<Img, String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return decode_png(bytes);
    }
    let (w, h, comps, adobe) = jpeg_header(bytes).ok_or("the image is neither PNG nor JPEG")?;
    if w == 0 || h == 0 {
        return Err("the JPEG image has no size".into());
    }
    let cs = match comps {
        1 => "DeviceGray",
        3 => "DeviceRGB",
        4 => "DeviceCMYK",
        _ => return Err("the JPEG image has an unusual number of colour components".into()),
    };
    let mut dict = Dict::new()
        .with("Type", Obj::name("XObject"))
        .with("Subtype", Obj::name("Image"))
        .with("Width", Obj::Int(w as i64))
        .with("Height", Obj::Int(h as i64))
        .with("ColorSpace", Obj::name(cs))
        .with("BitsPerComponent", Obj::Int(8))
        .with("Filter", Obj::name("DCTDecode"));
    if comps == 4 && adobe {
        // Adobe's CMYK JPEGs store inverted values.
        dict.set("Decode", Obj::nums(&[1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0]));
    }
    Ok(Img { w, h, dict, data: bytes.to_vec(), alpha: None })
}

impl EditSession {
    /// Add an image XObject (and its soft mask); its id and pixel size.
    fn add_image(&mut self, bytes: &[u8]) -> Result<(Id, u32, u32), String> {
        let img = image_of(bytes)?;
        let mut dict = img.dict;
        if let Some(alpha) = img.alpha {
            let sm = Dict::new()
                .with("Type", Obj::name("XObject"))
                .with("Subtype", Obj::name("Image"))
                .with("Width", Obj::Int(img.w as i64))
                .with("Height", Obj::Int(img.h as i64))
                .with("ColorSpace", Obj::name("DeviceGray"))
                .with("BitsPerComponent", Obj::Int(8));
            let sid = self.add(crate::font::flate_stream(sm, &alpha));
            dict.set("SMask", Obj::reference(sid));
        }
        let obj = if dict.name("Filter").is_some() { Obj::Stream(dict, img.data) } else { crate::font::flate_stream(dict, &img.data) };
        Ok((self.add(obj), img.w, img.h))
    }

    /// A vector stamp (standard, localized or dynamic).
    pub fn add_stamp(&mut self, spec: &StampSpec) -> Result<Id, String> {
        self.check_annotate()?;
        self.page_count_check(spec.page)?;
        let label = crate::font::nfc(spec.label.as_deref().unwrap_or(spec.name.label()));
        let sub = spec.sub.as_deref().map(crate::font::nfc);
        let mut inner = spec.rect;
        if inner.width() < 2.0 || inner.height() < 2.0 {
            inner = centred(spec.rect.center(), natural_size(&label.to_uppercase(), sub.as_deref()));
        }
        let color = spec.color.unwrap_or(spec.name.color());
        let mut d = self.annot_base(spec.page, "Stamp", Rect::ZERO, color);
        d.set("Name", Obj::name(spec.name.name()));
        let mut look = Dict::new().with("Label", Obj::text(&label));
        if let Some(sub) = &sub {
            look.set("Sub", Obj::text(sub));
            d.set("Contents", Obj::text(&format!("{label}\n{sub}")));
        } else {
            d.set("Contents", Obj::text(&label));
        }
        d.set("PdfrustStamp", Obj::Dict(look));
        d.set("Subj", Obj::text(&label));
        d.set("IT", Obj::name("Stamp"));
        if spec.opacity < 1.0 {
            d.set("CA", Obj::num((spec.opacity.clamp(0.0, 1.0) as f64 * 1000.0).round() / 1000.0));
        }
        d.set("BS", Obj::Dict(Dict::new().with("W", Obj::Int(0))));
        self.insert_box(spec.page, d, inner, spec.rotation, None)
    }

    /// Insert a stamp whose box is known (page space) and draw it: the
    /// vector stamp, or `content` (with `resources`) drawn in the box's
    /// own `w` x `h` space.
    fn insert_box(&mut self, page: usize, d: Dict, inner: Rect, rotation: f64, content: Option<(String, Dict)>) -> Result<Id, String> {
        let geo = *self.page_count_check(page)?;
        let id = self.add(Obj::Dict(d));
        let mut annots = self.page_annots(page);
        annots.push(Obj::reference(id));
        self.set_page_annots(page, annots);
        let mut a = self.annotation(page, id).ok_or("the annotation is missing")?;
        a.shape = Shape::Box { inner };
        a.rotation = rotation.rem_euclid(360.0);
        let built = match content {
            None => self.build_appearance(&a, &geo)?,
            Some((content, resources)) => {
                let (w, h, rot, rect, total) = stamp_frame(&geo, inner, a.rotation);
                let mut p = Pen::new();
                p.save().cm(Affine::new([w, 0.0, 0.0, h, 0.0, 0.0])).raw(&content).restore();
                let mut b = Built::new(p.s, Rect::new(0.0, 0.0, w, h), rect, a.opacity);
                if total != 0.0 {
                    b.matrix = Some(rot);
                }
                b.resources = resources;
                b.extra.push(("Rotate".into(), Obj::num(total.round())));
                b
            }
        };
        let mut d = self.get_dict(id).ok_or("the annotation is missing")?;
        self.set_appearance(&mut d, built);
        self.put(id, Obj::Dict(d));
        self.touch(page);
        Ok(id)
    }

    /// An image (PNG, with transparency; JPEG) as a stamp in `rect` (page
    /// space; the image keeps its proportions inside it; zero height: the
    /// height follows from the width). `name` is the stamp's `/Name`.
    pub fn add_image_stamp(&mut self, page: usize, rect: Rect, image: &[u8], name: Option<&str>) -> Result<Id, String> {
        self.check_annotate()?;
        self.page_count_check(page)?;
        let (img, w, h) = self.add_image(image)?;
        let inner = fit_aspect(rect, w as f64 / h.max(1) as f64);
        let mut d = self.annot_base(page, "Stamp", Rect::ZERO, [0.0, 0.0, 0.0]);
        d.set("Name", Obj::name(name.unwrap_or("Image")));
        d.set("IT", Obj::name("StampImage"));
        d.set("BS", Obj::Dict(Dict::new().with("W", Obj::Int(0))));
        let resources = Dict::new().with("XObject", Obj::Dict(Dict::new().with("Im0", Obj::reference(img))));
        self.insert_box(page, d, inner, 0.0, Some(("/Im0 Do\n".into(), resources)))
    }

    /// The first page of the PDF `pdf` as a stamp in `rect` (page space,
    /// proportions kept): its content and resources imported as a form
    /// XObject.
    pub fn add_pdf_stamp(&mut self, page: usize, rect: Rect, pdf: &[u8]) -> Result<Id, String> {
        self.check_annotate()?;
        self.page_count_check(page)?;
        let src = hayro_syntax::Pdf::new(pdf.to_vec()).map_err(|e| format!("the PDF cannot be read: {e:?}"))?;
        let pages = src.pages();
        let first = pages.first().ok_or("the PDF has no pages")?;
        let content = first.page_stream().unwrap_or(&[]).to_vec();
        // The page's resources, inherited from the page tree if need be.
        let mut res: Option<Obj> = None;
        let mut node = Some(first.raw().clone());
        for _ in 0..32 {
            let Some(n) = node else { break };
            let owned = crate::obj::from_dict(&n, 0);
            if let Some(r) = owned.get("Resources") {
                res = Some(r.clone());
                break;
            }
            node = n.get::<hayro_syntax::object::Dict<'_>>(b"Parent");
        }
        let get = |id: Id| src.xref().get::<hayro_syntax::object::Object<'_>>(crate::obj::ident(id)).map(full_object);
        let (root, objects) = collect(&get, &res.unwrap_or(Obj::Dict(Dict::new())))?;
        let ids = self.add_copies(&objects);
        let resources = crate::objcopy::relink(&root, &ids);
        let resources = match resources {
            Obj::Dict(d) => d,
            _ => Dict::new(),
        };
        let cb = first.intersected_crop_box();
        let (pw, ph) = first.render_dimensions();
        let m = first.initial_transform(false).as_coeffs();
        let form = Dict::new()
            .with("Type", Obj::name("XObject"))
            .with("Subtype", Obj::name("Form"))
            .with("BBox", Obj::nums(&[cb.x0, cb.y0, cb.x1, cb.y1]))
            .with("Matrix", Obj::nums(&m))
            .with("Resources", Obj::Dict(resources));
        let fid = self.add(crate::font::flate_stream(form, &content));
        let (pw, ph) = (pw as f64, ph as f64);
        let inner = fit_aspect(rect, pw / ph.max(1e-6));
        let mut d = self.annot_base(page, "Stamp", Rect::ZERO, [0.0, 0.0, 0.0]);
        d.set("Name", Obj::name("Page"));
        d.set("IT", Obj::name("Stamp"));
        d.set("BS", Obj::Dict(Dict::new().with("W", Obj::Int(0))));
        let res = Dict::new().with("XObject", Obj::Dict(Dict::new().with("P0", Obj::reference(fid))));
        // The form shows the page in (0, 0) - (pw, ph): scaled to the unit box.
        let content = format!("{} 0 0 {} 0 0 cm /P0 Do\n", crate::draw::fmt_num(1.0 / pw.max(1e-6)), crate::draw::fmt_num(1.0 / ph.max(1e-6)));
        self.insert_box(page, d, inner, 0.0, Some((content, res)))
    }

    /// A signature (Fill & Sign) in `rect` (page space, proportions kept):
    /// the drawn strokes in `color`, or the image.
    pub fn add_signature(&mut self, page: usize, rect: Rect, signature: &SignatureBlob, color: [f32; 3]) -> Result<Id, String> {
        self.check_annotate()?;
        self.page_count_check(page)?;
        match signature {
            SignatureBlob::Image(bytes) => {
                let id = self.add_image_stamp(page, rect, bytes, Some("Signature"))?;
                let mut d = self.get_dict(id).ok_or("the signature is missing")?;
                d.set("Subj", Obj::text("Signature"));
                self.put(id, Obj::Dict(d));
                Ok(id)
            }
            SignatureBlob::Ink { strokes, width, aspect } => {
                let inner = fit_aspect(rect, *aspect);
                let mut d = self.annot_base(page, "Stamp", Rect::ZERO, color);
                d.set("Name", Obj::name("Signature"));
                d.set("IT", Obj::name("Stamp"));
                d.set("Subj", Obj::text("Signature"));
                d.set("C", color_obj(Some(color)));
                d.set("BS", Obj::Dict(Dict::new().with("W", Obj::Int(0))));
                // Drawn in the box's own size so that the pen stays round.
                let (bw, bh) = (inner.width(), inner.height());
                let mut q = Pen::new();
                q.save().cm(Affine::new([1.0 / bw.max(1e-6), 0.0, 0.0, 1.0 / bh.max(1e-6), 0.0, 0.0]));
                q.rgb(color, true).cap_join(1, 1).width(width * bh);
                for s in strokes {
                    let pts: Vec<Point> = s.iter().map(|v| Point::new(v.x * bw, (1.0 - v.y) * bh)).collect();
                    q.polyline(&pts, false).stroke();
                }
                q.restore();
                self.insert_box(page, d, inner, 0.0, Some((q.s, Dict::new())))
            }
        }
    }
}

/// The largest box of proportions `aspect` (width / height) centred in
/// `r`; a zero height in `r` takes the height from the width.
fn fit_aspect(r: Rect, aspect: f64) -> Rect {
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 1.0 };
    let r = Rect::from_points(Point::new(r.x0, r.y0), Point::new(r.x1, r.y1));
    let (w, h) = if r.height() < 1.0 {
        let w = r.width().max(20.0);
        (w, w / aspect)
    } else if r.width() / r.height() > aspect {
        (r.height() * aspect, r.height())
    } else {
        (r.width(), r.width() / aspect)
    };
    let c = if r.height() < 1.0 { Point::new(r.center().x, r.y0 + h * 0.5) } else { r.center() };
    Rect::new(c.x - w * 0.5, c.y - h * 0.5, c.x + w * 0.5, c.y + h * 0.5)
}

/// A reusable signature for Fill & Sign, to be kept by the application
/// ([`SignatureBlob::to_bytes`], [`SignatureBlob::from_bytes`]).
#[derive(Debug, Clone, PartialEq)]
pub enum SignatureBlob {
    /// Drawn strokes in a unit box (x right, y down, 0..1 each), the pen
    /// width relative to the box height, the box's width / height.
    Ink { strokes: Vec<Vec<Point>>, width: f64, aspect: f64 },
    /// A PNG or JPEG image.
    Image(Arc<Vec<u8>>),
}

const SIG_MAGIC: &[u8] = b"PDFRUST-SIG\x01";

impl SignatureBlob {
    /// From strokes drawn in page space (any size) with a pen of `width`
    /// points: normalized to their bounding box.
    pub fn from_strokes(strokes: &[Vec<Point>], width: f64) -> Option<Self> {
        let b = crate::model::bbox_of(strokes.iter().flatten().copied())?;
        let pad = width * 0.5;
        let b = b.inflate(pad, pad);
        let (w, h) = (b.width().max(1e-6), b.height().max(1e-6));
        let strokes = strokes
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| s.iter().map(|p| Point::new((p.x - b.x0) / w, (p.y - b.y0) / h)).collect())
            .collect();
        Some(SignatureBlob::Ink { strokes, width: width / h, aspect: w / h })
    }

    pub fn image(bytes: Vec<u8>) -> Result<Self, String> {
        image_of(&bytes)?;
        Ok(SignatureBlob::Image(Arc::new(bytes)))
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = SIG_MAGIC.to_vec();
        match self {
            SignatureBlob::Ink { strokes, width, aspect } => {
                out.push(0);
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&aspect.to_le_bytes());
                out.extend_from_slice(&(strokes.len() as u32).to_le_bytes());
                for s in strokes {
                    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                    for p in s {
                        out.extend_from_slice(&(p.x as f32).to_le_bytes());
                        out.extend_from_slice(&(p.y as f32).to_le_bytes());
                    }
                }
            }
            SignatureBlob::Image(b) => {
                out.push(1);
                out.extend_from_slice(&(b.len() as u32).to_le_bytes());
                out.extend_from_slice(b);
            }
        }
        out
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if !b.starts_with(SIG_MAGIC) {
            return Err("not a saved signature".into());
        }
        let mut r = crate::objcopy::Reader { b, i: SIG_MAGIC.len() };
        let kind = r.bytes_n(1)?[0];
        match kind {
            0 => {
                let width = r.f64()?;
                let aspect = r.f64()?;
                let n = r.u32()? as usize;
                let mut strokes = Vec::with_capacity(n.min(10_000));
                for _ in 0..n {
                    let m = r.u32()? as usize;
                    let mut s = Vec::with_capacity(m.min(100_000));
                    for _ in 0..m {
                        let x = f32::from_le_bytes(r.bytes_n(4)?.try_into().unwrap()) as f64;
                        let y = f32::from_le_bytes(r.bytes_n(4)?.try_into().unwrap()) as f64;
                        s.push(Point::new(x, y));
                    }
                    strokes.push(s);
                }
                Ok(SignatureBlob::Ink { strokes, width, aspect })
            }
            1 => Ok(SignatureBlob::Image(Arc::new(r.bytes()?))),
            _ => Err("the saved signature is damaged".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        // 2026-11-22 13:05 UTC, shown at UTC+1.
        let t = StampTime::from_unix(1_795_352_700, 60);
        assert_eq!(t, StampTime { year: 2026, month: 11, day: 22, hour: 14, minute: 5 });
        assert_eq!(t.format(DateStyle::Croatian), "22.11.2026. 14:05");
        assert_eq!(t.format(DateStyle::English), "Nov 22, 2026 2:05 PM");
        assert_eq!(dynamic_text("Igor", &t, DateStyle::Iso), "Igor, 2026-11-22 14:05");
    }

    #[test]
    fn jpeg_headers() {
        // SOI, APP0 (len 16), SOF0 (len 17: 8 bits, 20 x 10, 3 components).
        let mut j = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
        j.extend_from_slice(&[0u8; 14]);
        j.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08, 0x00, 0x0a, 0x00, 0x14, 0x03]);
        j.extend_from_slice(&[0u8; 9]);
        assert_eq!(jpeg_header(&j), Some((20, 10, 3, false)));
        assert!(jpeg_header(b"not a jpeg").is_none());
    }

    #[test]
    fn signature_blobs_round_trip() {
        let s = SignatureBlob::from_strokes(&[vec![Point::new(10.0, 10.0), Point::new(50.0, 30.0)], vec![Point::new(20.0, 40.0)]], 2.0).unwrap();
        let back = SignatureBlob::from_bytes(&s.to_bytes()).unwrap();
        let (SignatureBlob::Ink { strokes: a, aspect: x, .. }, SignatureBlob::Ink { strokes: b, aspect: y, .. }) = (&s, &back) else { panic!() };
        assert_eq!(a.len(), b.len());
        assert!((x - y).abs() < 1e-9);
        assert!((a[0][1].x - b[0][1].x).abs() < 1e-5);
    }
}
