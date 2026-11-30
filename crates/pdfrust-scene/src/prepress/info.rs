//! Print-production information about a document: output intents and their
//! ICC profiles, the PDF/X version, fonts (embedded or not), images with
//! their effective resolution, colour spaces and spot colours.
//!
//! Document-level data comes from the catalog and the information
//! dictionary. Fonts are read from the resources of each page, its form
//! XObjects, patterns and annotation appearances. Images, colour spaces and
//! spot colours are what each page actually paints: the page is interpreted
//! with a device that only records (no image is decoded).

use std::collections::{HashMap, HashSet};

use hayro_interpret::color::{ColorSpace, ColorSpaceInfo};
use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Object, Stream};
use hayro_interpret::pattern::Pattern;
use hayro_interpret::{
    BlendMode, CacheKey, ClipPath, Device, DrawMode, DrawProps, GroupAttributes, Image, ImageDrawProps, Paint, SoftMask,
    interpret_page,
};
use pdfrust_core::kurbo::BezPath;

/// Images below this effective resolution are flagged.
pub const LOW_PPI: f64 = 150.0;
/// Image placements listed at most.
const MAX_IMAGES: usize = 2000;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct IccInfo {
    /// The profile description (`desc` tag).
    pub description: Option<String>,
    /// Data colour space signature: "CMYK", "RGB", "GRAY", ...
    pub color_space: String,
    /// "2.1", "4.3", ...
    pub version: String,
    pub bytes: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct OutputIntent {
    /// `/S`: GTS_PDFX, GTS_PDFA1, ISO_PDFE1, ...
    pub subtype: String,
    pub condition_identifier: Option<String>,
    pub condition: Option<String>,
    pub registry: Option<String>,
    pub info: Option<String>,
    pub profile: Option<IccInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FontInfo {
    /// `/BaseFont` (without a subset prefix).
    pub name: String,
    /// Type1, TrueType, Type0, Type3, ...
    pub subtype: String,
    pub embedded: bool,
    /// The name has a subset prefix (`ABCDEF+`).
    pub subset: bool,
    /// First page (0-based) it is used on.
    pub first_page: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageInfo {
    /// Page (0-based) of this placement.
    pub page: usize,
    pub pixels: (u32, u32),
    /// Placed size in millimetres (`/UserUnit` applied).
    pub size_mm: (f64, f64),
    /// Effective resolution across the image's width and height.
    pub ppi: (f64, f64),
    pub color_space: String,
    pub bits: Option<u8>,
    /// A stencil mask (`/ImageMask`).
    pub mask: bool,
}

impl ImageInfo {
    pub fn min_ppi(&self) -> f64 {
        self.ppi.0.min(self.ppi.1)
    }

    pub fn low_res(&self) -> bool {
        !self.mask && self.min_ppi() < LOW_PPI
    }
}

/// What [`crate::Document::print_info`] gathers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PrintInfo {
    pub pdf_version: String,
    /// `GTS_PDFXVersion` (information dictionary or XMP).
    pub pdfx_version: Option<String>,
    pub pdfx_conformance: Option<String>,
    /// `/Trapped` of the information dictionary.
    pub trapped: Option<String>,
    pub output_intents: Vec<OutputIntent>,
    pub fonts: Vec<FontInfo>,
    pub images: Vec<ImageInfo>,
    /// More placements than listed.
    pub images_truncated: bool,
    /// Colour spaces painted with, and how many times.
    pub color_spaces: Vec<(String, usize)>,
    /// Spot colour names (Separation and DeviceN colorants other than the
    /// process colours, `All` and `None`).
    pub spot_colors: Vec<String>,
    /// Blending colour spaces of transparency groups (`/Group /CS` of the
    /// pages and form XObjects), without repeats.
    pub group_spaces: Vec<String>,
    /// Final size and bleed of each page looked at.
    pub geometry: Vec<crate::prepress::boxes::Geometry>,
    /// Pages looked at so far, of `pages_total`.
    pub pages_done: usize,
    pub pages_total: usize,
}

impl PrintInfo {
    pub fn low_res_images(&self) -> usize {
        self.images.iter().filter(|i| i.low_res()).count()
    }

    pub fn unembedded_fonts(&self) -> usize {
        self.fonts.iter().filter(|f| !f.embedded).count()
    }
}

/// Text of a PDF string (UTF-16 with BOM, else PDFDocEncoding read as
/// Latin-1).
pub(crate) fn text(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 3 && bytes[..3] == [0xEF, 0xBB, 0xBF] {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    bytes.iter().map(|&b| b as char).collect()
}

fn dict_text(d: &Dict<'_>, key: &[u8]) -> Option<String> {
    match d.get::<Object<'_>>(key)? {
        Object::String(s) => Some(text(s.as_bytes())),
        Object::Name(n) => Some(n.as_str().to_owned()),
        _ => None,
    }
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty())
}

/// Description, colour space and version of an ICC profile.
pub(crate) fn icc_info(data: &[u8]) -> Option<IccInfo> {
    if data.len() < 132 || &data[36..40] != b"acsp" {
        return None;
    }
    let be32 = |o: usize| data.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let color_space = String::from_utf8_lossy(&data[16..20]).trim().to_owned();
    let version = format!("{}.{}", data[8], data[9] >> 4);
    let count = be32(128)?;
    let mut description = None;
    for i in 0..count.min(256) {
        let at = 132 + i * 12;
        if data.get(at..at + 4) != Some(b"desc") {
            continue;
        }
        let (off, len) = (be32(at + 4)?, be32(at + 8)?);
        let tag = data.get(off..off.checked_add(len)?)?;
        description = match tag.get(..4)? {
            b"desc" => {
                let n = u32::from_be_bytes(tag.get(8..12)?.try_into().ok()?) as usize;
                let s = tag.get(12..12 + n)?;
                Some(String::from_utf8_lossy(s).trim_end_matches('\0').trim().to_owned())
            }
            b"mluc" => {
                let rec_size = u32::from_be_bytes(tag.get(12..16)?.try_into().ok()?) as usize;
                let n = u32::from_be_bytes(tag.get(8..12)?.try_into().ok()?) as usize;
                if n == 0 || rec_size < 12 {
                    None
                } else {
                    let r = 16;
                    let slen = u32::from_be_bytes(tag.get(r + 4..r + 8)?.try_into().ok()?) as usize;
                    let soff = u32::from_be_bytes(tag.get(r + 8..r + 12)?.try_into().ok()?) as usize;
                    let s = tag.get(soff..soff + slen)?;
                    let units: Vec<u16> = s.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                    Some(String::from_utf16_lossy(&units).trim_end_matches('\0').trim().to_owned())
                }
            }
            _ => None,
        };
        break;
    }
    Some(IccInfo { description: description.filter(|d| !d.is_empty()), color_space, version, bytes: data.len() })
}

/// `GTS_PDFXVersion` (and conformance) from XMP metadata.
pub(crate) fn xmp_value(xmp: &str, key: &str) -> Option<String> {
    // Attribute form: key="value".
    for prefix in ["pdfxid:", "pdfx:"] {
        let k = format!("{prefix}{key}");
        if let Some(i) = xmp.find(&k) {
            let rest = &xmp[i + k.len()..];
            let rest = rest.trim_start();
            if let Some(r) = rest.strip_prefix('=') {
                let r = r.trim_start();
                let q = r.chars().next()?;
                if q == '"' || q == '\'' {
                    let end = r[1..].find(q)?;
                    return Some(r[1..1 + end].trim().to_owned()).filter(|s| !s.is_empty());
                }
            } else if let Some(r) = rest.strip_prefix('>') {
                let end = r.find('<')?;
                return Some(r[..end].trim().to_owned()).filter(|s| !s.is_empty());
            }
        }
    }
    None
}

/// Whether ICC profile streams are Lab profiles, by object.
pub(crate) type LabProfiles = HashMap<(i32, i32), bool>;

/// A short name of a colour space given as a PDF object (image
/// dictionaries, group `/CS`).
pub(crate) fn cs_object_name(o: &Object<'_>, labs: &mut LabProfiles) -> String {
    match o {
        Object::Name(n) => n.as_str().to_owned(),
        Object::Array(a) => {
            let mut it = a.flex_iter();
            let Some(kind) = it.next::<Name<'_>>() else { return "Unknown".into() };
            match kind.as_str() {
                "ICCBased" => {
                    let s = it.next::<Stream<'_>>();
                    // The profile's data colour space: Lab profiles have
                    // three components too.
                    let lab = s.as_ref().is_some_and(|s| {
                        let id = (s.obj_id().obj_number as i32, s.obj_id().gen_number as i32);
                        *labs.entry(id).or_insert_with(|| s.decoded().ok().is_some_and(|d| d.get(16..20) == Some(b"Lab ")))
                    });
                    let n = s.and_then(|s| s.dict().get::<u8>(b"N"));
                    match n {
                        _ if lab => "ICCBased Lab".into(),
                        Some(1) => "ICCBased Gray".into(),
                        Some(3) => "ICCBased RGB".into(),
                        Some(4) => "ICCBased CMYK".into(),
                        _ => "ICCBased".into(),
                    }
                }
                "Indexed" | "I" => {
                    let base = it.next::<Object<'_>>().map(|b| cs_object_name(&b, labs)).unwrap_or_default();
                    format!("Indexed {base}")
                }
                "Separation" => {
                    let name = it.next::<Name<'_>>().map(|n| n.as_str().to_owned()).unwrap_or_default();
                    format!("Separation {name}")
                }
                "DeviceN" | "NChannel" => "DeviceN".into(),
                other => other.to_owned(),
            }
        }
        _ => "Unknown".into(),
    }
}

/// A short name of a colour space hayro resolved.
pub fn color_space_name(cs: &ColorSpace) -> String {
    match cs.info() {
        ColorSpaceInfo::DeviceGray => "DeviceGray".into(),
        ColorSpaceInfo::DeviceRgb => "DeviceRGB".into(),
        ColorSpaceInfo::DeviceCmyk => "DeviceCMYK".into(),
        ColorSpaceInfo::IccBased { components: 1, .. } => "ICCBased Gray".into(),
        ColorSpaceInfo::IccBased { lab: true, .. } => "ICCBased Lab".into(),
        ColorSpaceInfo::IccBased { components: 3, .. } => "ICCBased RGB".into(),
        ColorSpaceInfo::IccBased { components: 4, .. } => "ICCBased CMYK".into(),
        ColorSpaceInfo::IccBased { .. } => "ICCBased".into(),
        ColorSpaceInfo::CalGray => "CalGray".into(),
        ColorSpaceInfo::CalRgb => "CalRGB".into(),
        ColorSpaceInfo::Lab => "Lab".into(),
        ColorSpaceInfo::Indexed { base, .. } => format!("Indexed {}", color_space_name(&base)),
        ColorSpaceInfo::Separation { .. } => "Separation".into(),
        ColorSpaceInfo::DeviceN { .. } => "DeviceN".into(),
        ColorSpaceInfo::Pattern { .. } => "Pattern".into(),
    }
}

fn is_process(name: &str) -> bool {
    matches!(name, "Cyan" | "Magenta" | "Yellow" | "Black" | "All" | "None")
}

/// Records what a page paints.
pub(crate) struct InfoDevice<'i> {
    pub info: &'i mut Gather,
    pub page: usize,
    pub user_unit: f64,
    /// Tiling patterns being looked into.
    pub depth: u32,
}

/// Accumulated over pages.
#[derive(Default)]
pub(crate) struct Gather {
    pub color_spaces: HashMap<String, usize>,
    pub spots: Vec<String>,
    pub images: Vec<ImageInfo>,
    pub images_truncated: bool,
    /// Image placements already listed (key, page, rounded ppi).
    seen_images: HashSet<(u128, usize, u64)>,
    /// Blending spaces of transparency groups, in order found.
    pub group_spaces: Vec<String>,
    /// Tiling patterns whose cells were looked into.
    seen_tilings: HashSet<u128>,
    labs: LabProfiles,
}

impl Gather {
    fn spot(&mut self, n: &str) {
        if !is_process(n) && !self.spots.iter().any(|s| s == n) {
            self.spots.push(n.to_owned());
        }
    }

    fn group_space(&mut self, name: String) {
        if !self.group_spaces.contains(&name) {
            self.group_spaces.push(name);
        }
    }

    /// The `/Group /CS` of a page or form dictionary.
    pub(crate) fn group_dict(&mut self, d: &Dict<'_>) {
        if let Some(cs) = d.get::<Dict<'_>>(b"Group").and_then(|g| g.get::<Object<'_>>(b"CS")) {
            let name = cs_object_name(&cs, &mut self.labs);
            self.group_space(name);
        }
    }

    fn color_space(&mut self, cs: &ColorSpace) {
        let name = color_space_name(cs);
        *self.color_spaces.entry(name).or_default() += 1;
        let mut spot = |n: &str| {
            if !is_process(n) && !self.spots.iter().any(|s| s == n) {
                self.spots.push(n.to_owned());
            }
        };
        match cs.info() {
            ColorSpaceInfo::Separation { name, .. } => spot(&name),
            ColorSpaceInfo::DeviceN { names, .. } => names.iter().for_each(|n| spot(n)),
            ColorSpaceInfo::Indexed { base, .. } | ColorSpaceInfo::Pattern { underlying: base } => {
                if !matches!(base.info(), ColorSpaceInfo::DeviceGray) {
                    if let ColorSpaceInfo::Separation { name, .. } = base.info() {
                        spot(&name);
                    }
                    if let ColorSpaceInfo::DeviceN { names, .. } = base.info() {
                        names.iter().for_each(|n| spot(n));
                    }
                }
            }
            _ => {}
        }
    }

}

impl InfoDevice<'_> {
    fn paint(&mut self, paint: &Paint<'_>) {
        match paint {
            Paint::Color(c) => self.info.color_space(c.color_space()),
            Paint::Pattern(p) => match &**p {
                Pattern::Shading(s) => {
                    let cs = s.shading.color_space.clone();
                    self.info.color_space(&cs);
                }
                Pattern::Tiling(t) => {
                    *self.info.color_spaces.entry("Pattern".into()).or_default() += 1;
                    // What the cells paint (once per pattern).
                    if self.depth < 8 && self.info.seen_tilings.insert(t.cache_key()) {
                        self.depth += 1;
                        t.interpret(self, t.matrix, false);
                        self.depth -= 1;
                    }
                }
            },
        }
    }
}

impl<'a> Device<'a> for InfoDevice<'_> {
    fn draw_path(&mut self, _: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        if !matches!(mode, DrawMode::Invisible) {
            self.paint(&props.paint);
        }
    }
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn push_transparency_group_with(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode, group: &GroupAttributes) {
        if let Some(cs) = &group.color_space {
            let name = color_space_name(cs);
            self.info.group_space(name);
        }
    }
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        if !matches!(mode, DrawMode::Invisible) {
            self.paint(&props.paint);
        }
    }
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let key = image.cache_key();
        let (w, h) = (image.width(), image.height());
        let (dict, mask) = match &image {
            Image::Raster(r) => (r.stream().dict().clone(), false),
            Image::Stencil(s) => {
                self.paint(s.paint());
                (s.stream().dict().clone(), true)
            }
        };
        // `props.transform` maps the image's pixels (w x h) to page space.
        let c = props.transform.as_coeffs();
        let len_x = c[0].hypot(c[1]) * w as f64 * self.user_unit;
        let len_y = c[2].hypot(c[3]) * h as f64 * self.user_unit;
        let ppi = |px: u32, pt: f64| if pt > 0.0 { px as f64 / (pt / 72.0) } else { f64::INFINITY };
        let ppi = (ppi(w, len_x), ppi(h, len_y));
        let color_space = if mask {
            "Stencil mask".to_owned()
        } else {
            match dict.get::<Object<'_>>(b"ColorSpace").or_else(|| dict.get::<Object<'_>>(b"CS")) {
                Some(o) => {
                    // Separation, DeviceN and Indexed-over-them colorants.
                    let mut names = Vec::new();
                    crate::prepress::sep::colorant_names(&o, &mut names);
                    for n in &names {
                        self.info.spot(n);
                    }
                    cs_object_name(&o, &mut self.info.labs)
                }
                None if dict.get::<Name<'_>>(b"Filter").is_some_and(|f| f.as_str() == "JPXDecode") => "JPX (embedded)".into(),
                None => "Unknown".into(),
            }
        };
        *self.info.color_spaces.entry(color_space.clone()).or_default() += usize::from(!mask);
        let id = (key, self.page, ppi.0.min(ppi.1).round() as u64);
        if !self.info.seen_images.insert(id) {
            return;
        }
        if self.info.images.len() >= MAX_IMAGES {
            self.info.images_truncated = true;
            return;
        }
        self.info.images.push(ImageInfo {
            page: self.page,
            pixels: (w, h),
            size_mm: (len_x * 25.4 / 72.0, len_y * 25.4 / 72.0),
            ppi,
            color_space,
            bits: dict.get::<u8>(b"BitsPerComponent").or_else(|| dict.get::<u8>(b"BPC")),
            mask,
        });
    }
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// Fonts of a resource dictionary and everything it refers to.
pub(crate) fn walk_fonts(resources: &Dict<'_>, page: usize, fonts: &mut Vec<FontInfo>, seen: &mut HashSet<Vec<u8>>, depth: u32) {
    if depth > 24 {
        return;
    }
    if let Some(fd) = resources.get::<Dict<'_>>(b"Font") {
        for key in fd.keys() {
            let Some(font) = fd.get::<Dict<'_>>(key.as_ref()) else { continue };
            let id = font.obj_id().map_or_else(|| font.data().to_vec(), |o| format!("{}:{}", o.obj_number, o.gen_number).into_bytes());
            if !seen.insert(id) {
                continue;
            }
            fonts.push(font_info(&font, page));
            // Type 3 glyph procedures have resources of their own.
            if let Some(r) = font.get::<Dict<'_>>(b"Resources") {
                walk_fonts(&r, page, fonts, seen, depth + 1);
            }
        }
    }
    for sub in [&b"XObject"[..], b"Pattern"] {
        let Some(xd) = resources.get::<Dict<'_>>(sub) else { continue };
        for key in xd.keys() {
            let Some(s) = xd.get::<Stream<'_>>(key.as_ref()) else { continue };
            let id = format!("x{}:{}", s.obj_id().obj_number, s.obj_id().gen_number).into_bytes();
            if !seen.insert(id) {
                continue;
            }
            if let Some(r) = s.dict().get::<Dict<'_>>(b"Resources") {
                walk_fonts(&r, page, fonts, seen, depth + 1);
            }
        }
    }
}

fn font_info(font: &Dict<'_>, page: usize) -> FontInfo {
    let subtype = font.get::<Name<'_>>(b"Subtype").map(|n| n.as_str().to_owned()).unwrap_or_else(|| "Unknown".into());
    let base = font.get::<Name<'_>>(b"BaseFont").map(|n| n.as_str().to_owned()).unwrap_or_else(|| {
        if subtype == "Type3" { font.get::<Name<'_>>(b"Name").map(|n| n.as_str().to_owned()).unwrap_or_else(|| "(Type 3 font)".into()) } else { "(unnamed)".into() }
    });
    let descriptor = if subtype == "Type0" {
        font.get::<Array<'_>>(b"DescendantFonts")
            .and_then(|a| a.iter::<Dict<'_>>().next())
            .and_then(|d| d.get::<Dict<'_>>(b"FontDescriptor"))
    } else {
        font.get::<Dict<'_>>(b"FontDescriptor")
    };
    let embedded = subtype == "Type3"
        || descriptor.is_some_and(|d| d.contains_key(b"FontFile") || d.contains_key(b"FontFile2") || d.contains_key(b"FontFile3"));
    let (subset, name) = match base.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.chars().all(|c| c.is_ascii_uppercase()) => (true, rest.to_owned()),
        _ => (false, base),
    };
    FontInfo { name, subtype, embedded, subset, first_page: page }
}

pub(crate) fn document_level(pdf: &hayro_interpret::hayro_syntax::Pdf, out: &mut PrintInfo) {
    use hayro_interpret::hayro_syntax::PdfVersion;
    out.pdf_version = match pdf.version() {
        PdfVersion::Pdf10 => "1.0",
        PdfVersion::Pdf11 => "1.1",
        PdfVersion::Pdf12 => "1.2",
        PdfVersion::Pdf13 => "1.3",
        PdfVersion::Pdf14 => "1.4",
        PdfVersion::Pdf15 => "1.5",
        PdfVersion::Pdf16 => "1.6",
        PdfVersion::Pdf17 => "1.7",
        PdfVersion::Pdf20 => "2.0",
    }
    .to_owned();
    let xref = pdf.xref();
    if let Some(info) = xref.info_id().and_then(|id| xref.get::<Dict<'_>>(id)) {
        out.pdfx_version = dict_text(&info, b"GTS_PDFXVersion");
        out.pdfx_conformance = dict_text(&info, b"GTS_PDFXConformance");
        out.trapped = dict_text(&info, b"Trapped");
    }
    let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else { return };
    if out.pdfx_version.is_none() {
        let xmp = catalog.get::<Stream<'_>>(b"Metadata").and_then(|s| s.decoded().ok()).map(|d| String::from_utf8_lossy(&d).into_owned());
        if let Some(x) = xmp {
            out.pdfx_version = xmp_value(&x, "GTS_PDFXVersion");
            out.pdfx_conformance = out.pdfx_conformance.take().or_else(|| xmp_value(&x, "GTS_PDFXConformance"));
        }
    }
    if let Some(intents) = catalog.get::<Array<'_>>(b"OutputIntents") {
        for oi in intents.iter::<Dict<'_>>() {
            let profile = oi.get::<Stream<'_>>(b"DestOutputProfile").and_then(|s| s.decoded().ok()).and_then(|d| icc_info(&d));
            out.output_intents.push(OutputIntent {
                subtype: oi.get::<Name<'_>>(b"S").map(|n| n.as_str().to_owned()).unwrap_or_default(),
                condition_identifier: dict_text(&oi, b"OutputConditionIdentifier"),
                condition: dict_text(&oi, b"OutputCondition"),
                registry: dict_text(&oi, b"RegistryName"),
                info: dict_text(&oi, b"Info"),
                profile,
            });
        }
    }
}

/// Interpret one page with the recording device.
pub(crate) fn page_info<'a>(
    page: &hayro_interpret::hayro_syntax::page::Page<'a>,
    ctx: &mut hayro_interpret::Context<'a>,
    index: usize,
    user_unit: f64,
    gather: &mut Gather,
    fonts: &mut Vec<FontInfo>,
    seen_fonts: &mut HashSet<Vec<u8>>,
) {
    // `Page::resources` holds the (possibly inherited) dictionaries.
    let r = page.resources();
    let parts = [(&b"Font"[..], r.fonts.clone()), (&b"XObject"[..], r.x_objects.clone()), (&b"Pattern"[..], r.patterns.clone())];
    walk_resource_parts(&parts, index, fonts, seen_fonts);
    // Annotation appearances: a stream, or a dictionary of streams by
    // appearance state (check boxes, radio buttons: `/N << /On .. /Off .. >>`).
    if let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") {
        for a in annots.iter::<Dict<'_>>() {
            if let Some(ap) = a.get::<Dict<'_>>(b"AP") {
                for k in [&b"N"[..], b"R", b"D"] {
                    let mut streams = Vec::new();
                    if let Some(s) = ap.get::<Stream<'_>>(k) {
                        streams.push(s);
                    } else if let Some(states) = ap.get::<Dict<'_>>(k) {
                        for st in states.keys() {
                            if let Some(s) = states.get::<Stream<'_>>(st.as_ref()) {
                                streams.push(s);
                            }
                        }
                    }
                    for s in streams {
                        gather.group_dict(s.dict());
                        if let Some(res) = s.dict().get::<Dict<'_>>(b"Resources") {
                            walk_fonts(&res, index, fonts, seen_fonts, 1);
                        }
                    }
                }
            }
        }
    }
    // The page's own transparency group.
    gather.group_dict(page.raw());
    let mut device = InfoDevice { info: gather, page: index, user_unit, depth: 0 };
    interpret_page(page, ctx, &mut device);
}

/// The fonts of a page's resources (its forms, patterns and Type 3 glyph
/// resources included; not annotation appearances).
pub(crate) fn page_fonts(page: &hayro_interpret::hayro_syntax::page::Page<'_>, index: usize) -> Vec<FontInfo> {
    let r = page.resources();
    let parts = [(&b"Font"[..], r.fonts.clone()), (&b"XObject"[..], r.x_objects.clone()), (&b"Pattern"[..], r.patterns.clone())];
    let mut fonts = Vec::new();
    walk_resource_parts(&parts, index, &mut fonts, &mut HashSet::new());
    fonts
}

/// The ICC profiles named in a colour space dictionary (and its forms'
/// and patterns', one level deep): (components, Lab, description).
pub(crate) fn icc_profiles(spaces: &Dict<'_>, out: &mut Vec<(u8, bool, String)>) {
    for k in spaces.keys() {
        let Some(Object::Array(a)) = spaces.get::<Object<'_>>(k.as_ref()) else { continue };
        let mut it = a.flex_iter();
        if !it.next::<Name<'_>>().is_some_and(|n| n.as_str() == "ICCBased") {
            continue;
        }
        let Some(s) = it.next::<Stream<'_>>() else { continue };
        let Ok(data) = s.decoded() else { continue };
        let Some(info) = icc_info(&data) else { continue };
        let n = s.dict().get::<u8>(b"N").unwrap_or(0);
        let desc = info.description.unwrap_or_else(|| format!("ICC {}", info.color_space));
        let e = (n, info.color_space == "Lab", desc);
        if !out.contains(&e) {
            out.push(e);
        }
    }
}

/// `walk_fonts` over resource parts given separately (a page's inherited
/// resources).
fn walk_resource_parts(parts: &[(&[u8], Dict<'_>)], page: usize, fonts: &mut Vec<FontInfo>, seen: &mut HashSet<Vec<u8>>) {
    for (key, d) in parts {
        match *key {
            b"Font" => {
                for k in d.keys() {
                    let Some(font) = d.get::<Dict<'_>>(k.as_ref()) else { continue };
                    let id = font.obj_id().map_or_else(|| font.data().to_vec(), |o| format!("{}:{}", o.obj_number, o.gen_number).into_bytes());
                    if !seen.insert(id) {
                        continue;
                    }
                    fonts.push(font_info(&font, page));
                    if let Some(r) = font.get::<Dict<'_>>(b"Resources") {
                        walk_fonts(&r, page, fonts, seen, 1);
                    }
                }
            }
            _ => {
                for k in d.keys() {
                    let Some(s) = d.get::<Stream<'_>>(k.as_ref()) else { continue };
                    let id = format!("x{}:{}", s.obj_id().obj_number, s.obj_id().gen_number).into_bytes();
                    if !seen.insert(id) {
                        continue;
                    }
                    if let Some(r) = s.dict().get::<Dict<'_>>(b"Resources") {
                        walk_fonts(&r, page, fonts, seen, 1);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xmp_values_in_both_forms() {
        let a = r#"<rdf:Description pdfxid:GTS_PDFXVersion="PDF/X-4" />"#;
        assert_eq!(xmp_value(a, "GTS_PDFXVersion").as_deref(), Some("PDF/X-4"));
        let b = "<pdfx:GTS_PDFXVersion>PDF/X-1:2001</pdfx:GTS_PDFXVersion>";
        assert_eq!(xmp_value(b, "GTS_PDFXVersion").as_deref(), Some("PDF/X-1:2001"));
        assert_eq!(xmp_value("nothing", "GTS_PDFXVersion"), None);
    }

    #[test]
    fn pdf_text_strings() {
        assert_eq!(text(b"Coated FOGRA39"), "Coated FOGRA39");
        assert_eq!(text(&[0xFE, 0xFF, 0, b'A', 0x01, 0x0D]), "A\u{10D}");
    }
}
