//! Preflight: a document checked against a declarative profile
//! ([`PreflightProfile`]), with findings located on their pages
//! ([`PreflightReport`]).
//!
//! Page content comes from the inspector's recording of each page
//! (`inspect.rs`: colours, overprint, fonts, images, line widths,
//! transparency), total area coverage from a coarse separation of each page
//! (`sep.rs`, at [`PreflightProfile::tac_scale`] pixels per point), fonts,
//! output intents and spot colours from [`crate::Document::print_info`],
//! boxes from the page dictionaries and document features (forms,
//! JavaScript, embedded files, layers) from the catalog.
//!
//! Profiles are plain data and read/write a small text format, one rule per
//! line (`key = value severity`, `key = severity`, `key = off`, `#`
//! comments), see [`PreflightProfile::to_text`].

use std::fmt::Write as _;

use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Object};
use pdfrust_core::kurbo::Rect;
use pdfrust_core::PageSource;

use super::boxes::{BoxKind, Geometry};
use super::inspect::{HitObject, ObjectKind, PaintDesc};
use super::sep::{SepCache, SepRequest};
use crate::Document;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "info" => Some(Severity::Info),
            "warning" | "warn" => Some(Severity::Warning),
            "error" => Some(Severity::Error),
            _ => None,
        }
    }
}

/// What a finding is about (stable identifiers for grouping and texts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Check {
    ImageResolution,
    ColorSpace,
    IccBased,
    SpotCount,
    SpotNames,
    TotalInk,
    WhiteOverprint,
    BlackTextOverprint,
    RichBlackText,
    Hairline,
    FontNotEmbedded,
    Type3Font,
    Transparency,
    TrimBox,
    Bleed,
    TrimOutsideMedia,
    OutputIntent,
    Annotations,
    FormFields,
    JavaScript,
    EmbeddedFiles,
    Layers,
    PageSize,
}

impl Check {
    pub fn name(self) -> &'static str {
        match self {
            Check::ImageResolution => "image_resolution",
            Check::ColorSpace => "color_space",
            Check::IccBased => "icc_based",
            Check::SpotCount => "spot_count",
            Check::SpotNames => "spot_names",
            Check::TotalInk => "total_ink",
            Check::WhiteOverprint => "white_overprint",
            Check::BlackTextOverprint => "black_text_overprint",
            Check::RichBlackText => "rich_black_text",
            Check::Hairline => "hairline",
            Check::FontNotEmbedded => "font_not_embedded",
            Check::Type3Font => "type3_font",
            Check::Transparency => "transparency",
            Check::TrimBox => "trim_box",
            Check::Bleed => "bleed",
            Check::TrimOutsideMedia => "trim_outside_media",
            Check::OutputIntent => "output_intent",
            Check::Annotations => "annotations",
            Check::FormFields => "form_fields",
            Check::JavaScript => "javascript",
            Check::EmbeddedFiles => "embedded_files",
            Check::Layers => "layers",
            Check::PageSize => "page_size",
        }
    }
}

/// A rule with a threshold.
pub type Limit<T> = Option<(T, Severity)>;
/// A rule without one.
pub type Flag = Option<Severity>;

/// A preflight profile: which checks run, with which thresholds and
/// severities (`None`: the check is off).
#[derive(Debug, Clone, PartialEq)]
pub struct PreflightProfile {
    pub name: String,
    /// Images below this effective resolution (ppi): colour, gray, 1-bit.
    pub image_ppi_color: Limit<f64>,
    pub image_ppi_gray: Limit<f64>,
    pub image_ppi_bitmap: Limit<f64>,
    /// RGB, Lab and ICC RGB/Lab colours (CMYK required).
    pub require_cmyk: Flag,
    /// Any ICC-based colour (PDF/X-1a: device colours only).
    pub forbid_icc: Flag,
    /// More spot colours than this.
    pub max_spots: Limit<usize>,
    /// Spot colour names that differ only in case, spaces or a suffix.
    pub similar_spot_names: Flag,
    /// Total area coverage above this percentage.
    pub max_tac: Limit<f32>,
    /// Pixels per point of the coverage check's separation.
    pub tac_scale: f64,
    pub white_overprint: Flag,
    /// 100 % black text below this size (pt) that knocks out.
    pub black_text_overprint: Limit<f64>,
    /// Text in rich black (CMY under K) below this size (pt).
    pub rich_black_text: Limit<f64>,
    /// Strokes thinner than this (pt).
    pub hairline: Limit<f64>,
    pub fonts_not_embedded: Flag,
    pub type3_fonts: Flag,
    pub transparency: Flag,
    pub trim_box_missing: Flag,
    /// Bleed below this (mm) on some side.
    pub min_bleed_mm: Limit<f64>,
    pub trim_outside_media: Flag,
    pub output_intent_missing: Flag,
    /// The output intent's condition must contain this text.
    pub output_condition: Limit<String>,
    pub annotations: Flag,
    pub form_fields: Flag,
    pub javascript: Flag,
    pub embedded_files: Flag,
    pub layers: Flag,
    /// Pages of another final size or orientation than the first.
    pub page_size_mixed: Flag,
}

use Severity::{Error as E, Info as I, Warning as W};

impl PreflightProfile {
    /// Every check off.
    pub fn empty(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            image_ppi_color: None,
            image_ppi_gray: None,
            image_ppi_bitmap: None,
            require_cmyk: None,
            forbid_icc: None,
            max_spots: None,
            similar_spot_names: None,
            max_tac: None,
            tac_scale: 0.5,
            white_overprint: None,
            black_text_overprint: None,
            rich_black_text: None,
            hairline: None,
            fonts_not_embedded: None,
            type3_fonts: None,
            transparency: None,
            trim_box_missing: None,
            min_bleed_mm: None,
            trim_outside_media: None,
            output_intent_missing: None,
            output_condition: None,
            annotations: None,
            form_fields: None,
            javascript: None,
            embedded_files: None,
            layers: None,
            page_size_mixed: None,
        }
    }

    fn press(name: &str) -> Self {
        Self {
            image_ppi_color: Some((250.0, W)),
            image_ppi_gray: Some((250.0, W)),
            image_ppi_bitmap: Some((800.0, W)),
            similar_spot_names: Some(W),
            max_tac: Some((320.0, W)),
            white_overprint: Some(E),
            black_text_overprint: Some((12.0, W)),
            rich_black_text: Some((12.0, W)),
            hairline: Some((0.25, W)),
            fonts_not_embedded: Some(E),
            trim_box_missing: Some(E),
            min_bleed_mm: Some((3.0, W)),
            trim_outside_media: Some(E),
            output_intent_missing: Some(E),
            annotations: Some(W),
            form_fields: Some(E),
            javascript: Some(E),
            embedded_files: Some(W),
            layers: Some(I),
            page_size_mixed: Some(W),
            ..Self::empty(name)
        }
    }

    /// PDF/X-1a: CMYK and spot colours only (no ICC), no transparency,
    /// embedded fonts, a TrimBox, an output intent.
    pub fn pdfx_1a() -> Self {
        Self { require_cmyk: Some(E), forbid_icc: Some(E), transparency: Some(E), type3_fonts: Some(W), ..Self::press("PDF/X-1a") }
    }

    /// PDF/X-4: colour-managed and transparent content allowed.
    pub fn pdfx_4() -> Self {
        Self { require_cmyk: Some(I), layers: Some(I), ..Self::press("PDF/X-4") }
    }

    /// Digital print: RGB fine, modest resolution and bleed.
    pub fn digital_print() -> Self {
        Self {
            image_ppi_color: Some((150.0, W)),
            image_ppi_gray: Some((150.0, W)),
            image_ppi_bitmap: Some((300.0, W)),
            max_tac: None,
            black_text_overprint: None,
            rich_black_text: None,
            output_intent_missing: None,
            min_bleed_mm: Some((2.0, W)),
            form_fields: Some(W),
            javascript: Some(W),
            ..Self::press("Digital print")
        }
    }

    /// Newspaper (coldset): low ink limit, CMYK, few spots.
    pub fn newspaper() -> Self {
        Self {
            image_ppi_color: Some((150.0, W)),
            image_ppi_gray: Some((150.0, W)),
            image_ppi_bitmap: Some((600.0, W)),
            require_cmyk: Some(E),
            max_spots: Some((0, W)),
            max_tac: Some((240.0, E)),
            hairline: Some((0.3, W)),
            rich_black_text: Some((14.0, E)),
            output_intent_missing: Some(W),
            ..Self::press("Newspaper")
        }
    }

    /// Office printing: only what keeps a file from printing well.
    pub fn office() -> Self {
        Self {
            image_ppi_color: Some((96.0, I)),
            image_ppi_gray: Some((96.0, I)),
            image_ppi_bitmap: Some((200.0, I)),
            fonts_not_embedded: Some(W),
            hairline: Some((0.1, I)),
            javascript: Some(I),
            page_size_mixed: Some(I),
            ..Self::empty("Office")
        }
    }

    pub fn builtin() -> Vec<PreflightProfile> {
        vec![Self::pdfx_1a(), Self::pdfx_4(), Self::digital_print(), Self::newspaper(), Self::office()]
    }

    /// The profile as text (see the module documentation).
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "name = {}", self.name);
        let flag = |s: &mut String, k: &str, f: &Flag| {
            let _ = writeln!(s, "{k} = {}", f.map_or("off", |v| v.name()));
        };
        let num = |s: &mut String, k: &str, f: Option<(String, Severity)>| {
            let _ = match f {
                Some((v, sev)) => writeln!(s, "{k} = {v} {}", sev.name()),
                None => writeln!(s, "{k} = off"),
            };
        };
        let n = |l: &Limit<f64>| l.map(|(v, sv)| (format!("{v}"), sv));
        num(&mut s, "image_ppi_color", n(&self.image_ppi_color));
        num(&mut s, "image_ppi_gray", n(&self.image_ppi_gray));
        num(&mut s, "image_ppi_bitmap", n(&self.image_ppi_bitmap));
        flag(&mut s, "require_cmyk", &self.require_cmyk);
        flag(&mut s, "forbid_icc", &self.forbid_icc);
        num(&mut s, "max_spots", self.max_spots.map(|(v, sv)| (v.to_string(), sv)));
        flag(&mut s, "similar_spot_names", &self.similar_spot_names);
        num(&mut s, "max_tac", self.max_tac.map(|(v, sv)| (format!("{v}"), sv)));
        let _ = writeln!(s, "tac_scale = {}", self.tac_scale);
        flag(&mut s, "white_overprint", &self.white_overprint);
        num(&mut s, "black_text_overprint", n(&self.black_text_overprint));
        num(&mut s, "rich_black_text", n(&self.rich_black_text));
        num(&mut s, "hairline", n(&self.hairline));
        flag(&mut s, "fonts_not_embedded", &self.fonts_not_embedded);
        flag(&mut s, "type3_fonts", &self.type3_fonts);
        flag(&mut s, "transparency", &self.transparency);
        flag(&mut s, "trim_box_missing", &self.trim_box_missing);
        num(&mut s, "min_bleed_mm", n(&self.min_bleed_mm));
        flag(&mut s, "trim_outside_media", &self.trim_outside_media);
        flag(&mut s, "output_intent_missing", &self.output_intent_missing);
        num(&mut s, "output_condition", self.output_condition.clone().map(|(v, sv)| (format!("\"{v}\""), sv)));
        flag(&mut s, "annotations", &self.annotations);
        flag(&mut s, "form_fields", &self.form_fields);
        flag(&mut s, "javascript", &self.javascript);
        flag(&mut s, "embedded_files", &self.embedded_files);
        flag(&mut s, "layers", &self.layers);
        flag(&mut s, "page_size_mixed", &self.page_size_mixed);
        s
    }

    /// A profile from [`to_text`](Self::to_text)'s format; keys not given
    /// are off. Errors name the line.
    pub fn from_text(text: &str) -> Result<Self, String> {
        let mut p = Self::empty("Custom");
        for (no, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let err = |m: &str| format!("line {}: {m}", no + 1);
            let (k, v) = line.split_once('=').ok_or_else(|| err("expected key = value"))?;
            let (k, v) = (k.trim(), v.trim());
            if k == "name" {
                p.name = v.to_owned();
                continue;
            }
            if k == "tac_scale" {
                p.tac_scale = v.parse::<f64>().ok().filter(|s| *s > 0.0 && *s <= 4.0).ok_or_else(|| err("bad tac_scale"))?;
                continue;
            }
            let off = v.eq_ignore_ascii_case("off");
            // `value severity`, or `severity` alone for flags.
            let (val, sev) = match v.rsplit_once(char::is_whitespace) {
                Some((a, b)) if Severity::parse(b).is_some() => (a.trim(), Severity::parse(b)),
                _ => ("", Severity::parse(v)),
            };
            let flag = |f: &mut Flag| -> Result<(), String> {
                *f = if off { None } else { Some(sev.ok_or_else(|| err("expected a severity or off"))?) };
                Ok(())
            };
            let num = |f: &mut Limit<f64>| -> Result<(), String> {
                *f = if off { None } else { Some((val.parse::<f64>().map_err(|_| err("expected a number"))?, sev.ok_or_else(|| err("expected a severity"))?)) };
                Ok(())
            };
            match k {
                "image_ppi_color" => num(&mut p.image_ppi_color)?,
                "image_ppi_gray" => num(&mut p.image_ppi_gray)?,
                "image_ppi_bitmap" => num(&mut p.image_ppi_bitmap)?,
                "black_text_overprint" => num(&mut p.black_text_overprint)?,
                "rich_black_text" => num(&mut p.rich_black_text)?,
                "hairline" => num(&mut p.hairline)?,
                "min_bleed_mm" => num(&mut p.min_bleed_mm)?,
                "max_tac" => {
                    let mut l = None;
                    num(&mut l)?;
                    p.max_tac = l.map(|(v, s)| (v as f32, s));
                }
                "max_spots" => {
                    let mut l = None;
                    num(&mut l)?;
                    p.max_spots = l.map(|(v, s)| (v.max(0.0) as usize, s));
                }
                "output_condition" => {
                    p.output_condition = if off {
                        None
                    } else {
                        Some((val.trim_matches('"').to_owned(), sev.ok_or_else(|| err("expected a severity"))?))
                    }
                }
                "require_cmyk" => flag(&mut p.require_cmyk)?,
                "forbid_icc" => flag(&mut p.forbid_icc)?,
                "similar_spot_names" => flag(&mut p.similar_spot_names)?,
                "white_overprint" => flag(&mut p.white_overprint)?,
                "fonts_not_embedded" => flag(&mut p.fonts_not_embedded)?,
                "type3_fonts" => flag(&mut p.type3_fonts)?,
                "transparency" => flag(&mut p.transparency)?,
                "trim_box_missing" => flag(&mut p.trim_box_missing)?,
                "trim_outside_media" => flag(&mut p.trim_outside_media)?,
                "output_intent_missing" => flag(&mut p.output_intent_missing)?,
                "annotations" => flag(&mut p.annotations)?,
                "form_fields" => flag(&mut p.form_fields)?,
                "javascript" => flag(&mut p.javascript)?,
                "embedded_files" => flag(&mut p.embedded_files)?,
                "layers" => flag(&mut p.layers)?,
                "page_size_mixed" => flag(&mut p.page_size_mixed)?,
                _ => return Err(err(&format!("unknown key {k}"))),
            }
        }
        Ok(p)
    }
}

/// One finding.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub check: Check,
    pub severity: Severity,
    pub message: String,
    /// The page (0-based), for page-level findings.
    pub page: Option<usize>,
    /// Where on the page (page space).
    pub bbox: Option<Rect>,
    /// The object's painting order (see [`crate::prepress::HitObject::order`]).
    pub object: Option<usize>,
}

/// Findings stop being listed per check and page past this many (a summary
/// finding counts the rest).
pub const MAX_FINDINGS_PER_CHECK_AND_PAGE: usize = 50;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PreflightReport {
    pub profile: String,
    pub findings: Vec<Finding>,
    pub pages_checked: usize,
    pub pages_total: usize,
    pub cancelled: bool,
}

impl PreflightReport {
    pub fn count(&self, s: Severity) -> usize {
        self.findings.iter().filter(|f| f.severity == s).count()
    }

    /// No errors.
    pub fn passed(&self) -> bool {
        self.count(Severity::Error) == 0
    }

    /// The report as plain text, one finding per line.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "Preflight: {} — {} errors, {} warnings, {} notes ({} of {} pages{})",
            self.profile,
            self.count(Severity::Error),
            self.count(Severity::Warning),
            self.count(Severity::Info),
            self.pages_checked,
            self.pages_total,
            if self.cancelled { ", cancelled" } else { "" }
        );
        for f in &self.findings {
            let page = f.page.map_or("document".to_owned(), |p| format!("page {}", p + 1));
            let at = f.bbox.map_or(String::new(), |b| format!(" at {:.1},{:.1} {:.1}x{:.1} pt", b.x0, b.y0, b.width(), b.height()));
            let _ = writeln!(s, "[{}] {} {}: {}{at}", f.severity.name().to_uppercase(), page, f.check.name(), f.message);
        }
        s
    }
}

/// Collects findings, capped per check and page.
struct Out {
    findings: Vec<Finding>,
    counts: std::collections::HashMap<(Check, Option<usize>), usize>,
}

impl Out {
    fn add(&mut self, check: Check, severity: Severity, page: Option<usize>, bbox: Option<Rect>, object: Option<usize>, message: String) {
        let n = self.counts.entry((check, page)).or_default();
        *n += 1;
        if *n <= MAX_FINDINGS_PER_CHECK_AND_PAGE {
            self.findings.push(Finding { check, severity, message, page, bbox, object });
        }
    }

    fn finish(mut self) -> Vec<Finding> {
        for ((check, page), n) in &self.counts {
            if *n > MAX_FINDINGS_PER_CHECK_AND_PAGE {
                let sev = self.findings.iter().find(|f| f.check == *check && f.page == *page).map_or(Severity::Info, |f| f.severity);
                self.findings.push(Finding {
                    check: *check,
                    severity: sev,
                    message: format!("{} more", n - MAX_FINDINGS_PER_CHECK_AND_PAGE),
                    page: *page,
                    bbox: None,
                    object: None,
                });
            }
        }
        self.findings.sort_by(|a, b| a.page.cmp(&b.page).then(b.severity.cmp(&a.severity)));
        self.findings
    }
}

/// A spot name reduced for comparison: lower case, no spaces or
/// punctuation, without a trailing coated/uncoated suffix.
fn spot_key(name: &str) -> String {
    let mut k: String = name.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect();
    for suffix in ["cvc", "cv", "c", "u", "m"] {
        if k.len() > suffix.len() + 2 && k.ends_with(suffix) && k[..k.len() - suffix.len()].ends_with(|c: char| c.is_ascii_digit()) {
            k.truncate(k.len() - suffix.len());
            break;
        }
    }
    k
}

fn is_rgb_like(space: &str) -> bool {
    ["DeviceRGB", "CalRGB", "Lab", "ICCBased RGB", "ICCBased Lab"].iter().any(|s| space == *s || space.ends_with(&format!(" {s}")))
}

/// Gray image spaces (1 component).
fn is_gray(space: &str) -> bool {
    ["DeviceGray", "CalGray", "ICCBased Gray", "Separation"].iter().any(|s| space.contains(s))
}

fn color_of(p: &Option<PaintDesc>) -> Option<&super::inspect::ColorDesc> {
    match p {
        Some(PaintDesc::Color(c)) => Some(c),
        _ => None,
    }
}

fn is_white(c: &super::inspect::ColorDesc) -> bool {
    match c.space.as_str() {
        "DeviceCMYK" | "ICCBased CMYK" => c.components.iter().all(|v| *v <= 0.0),
        "DeviceGray" | "ICCBased Gray" | "CalGray" => c.components.first().is_some_and(|v| *v >= 1.0),
        _ => false,
    }
}

/// 100 % black only (CMYK 0 0 0 1, or gray 0).
fn is_pure_black(c: &super::inspect::ColorDesc) -> bool {
    match c.space.as_str() {
        "DeviceCMYK" | "ICCBased CMYK" => c.components.len() >= 4 && c.components[..3].iter().all(|v| *v <= 0.0) && c.components[3] >= 1.0,
        "DeviceGray" | "ICCBased Gray" | "CalGray" => c.components.first().is_some_and(|v| *v <= 0.0),
        _ => false,
    }
}

fn is_rich_black(c: &super::inspect::ColorDesc) -> bool {
    matches!(c.space.as_str(), "DeviceCMYK" | "ICCBased CMYK")
        && c.components.len() >= 4
        && c.components[3] >= 0.9
        && c.components[..3].iter().sum::<f32>() > 0.15
}

fn page_checks(p: &PreflightProfile, page: usize, objects: &[&HitObject], out: &mut Out) {
    for o in objects {
        let at = Some(o.bbox);
        let id = Some(o.order);
        // Images.
        if let Some(im) = &o.image {
            let min = im.ppi.0.min(im.ppi.1);
            let rule = if im.stencil || im.bits == Some(1) {
                (p.image_ppi_bitmap, "1-bit")
            } else if is_gray(&im.color_space) {
                (p.image_ppi_gray, "gray")
            } else {
                (p.image_ppi_color, "colour")
            };
            if let (Some((limit, sev)), kind) = rule {
                if min.is_finite() && min < limit {
                    out.add(Check::ImageResolution, sev, Some(page), at, id, format!("{kind} image {}x{} px at {:.0} ppi (below {limit:.0})", im.pixels.0, im.pixels.1, min));
                }
            }
            if let Some(sev) = p.require_cmyk {
                if is_rgb_like(&im.color_space) {
                    out.add(Check::ColorSpace, sev, Some(page), at, id, format!("image in {}", im.color_space));
                }
            }
            if let Some(sev) = p.forbid_icc {
                if im.color_space.contains("ICCBased") {
                    out.add(Check::IccBased, sev, Some(page), at, id, format!("image in {}", im.color_space));
                }
            }
        }
        // Colours.
        for paint in [&o.fill, &o.stroke] {
            let space = match paint {
                Some(PaintDesc::Color(c)) => Some(c.space.as_str()),
                Some(PaintDesc::Shading { space, .. }) => Some(space.as_str()),
                _ => None,
            };
            let Some(space) = space else { continue };
            if let Some(sev) = p.require_cmyk {
                if is_rgb_like(space) {
                    out.add(Check::ColorSpace, sev, Some(page), at, id, format!("{:?} in {space}", o.kind));
                }
            }
            if let Some(sev) = p.forbid_icc {
                if space.contains("ICCBased") {
                    out.add(Check::IccBased, sev, Some(page), at, id, format!("{:?} in {space}", o.kind));
                }
            }
            if let (Some(sev), Some(c)) = (p.white_overprint, color_of(paint)) {
                if o.overprint.on && is_white(c) {
                    out.add(Check::WhiteOverprint, sev, Some(page), at, id, format!("white {:?} set to overprint (it disappears)", o.kind));
                }
            }
        }
        // Text.
        if o.kind == ObjectKind::Text {
            let size = o.font.as_ref().map_or(0.0, |f| f.size);
            if let (Some((limit, sev)), Some(c)) = (p.black_text_overprint, color_of(&o.fill)) {
                if size < limit && is_pure_black(c) && !o.overprint.on {
                    out.add(Check::BlackTextOverprint, sev, Some(page), at, id, format!("black text of {size:.1} pt knocks out (not set to overprint)"));
                }
            }
            if let (Some((limit, sev)), Some(c)) = (p.rich_black_text, color_of(&o.fill)) {
                if size < limit && is_rich_black(c) {
                    out.add(Check::RichBlackText, sev, Some(page), at, id, format!("rich black text of {size:.1} pt (C {:.0} M {:.0} Y {:.0} K {:.0})", c.components[0] * 100.0, c.components[1] * 100.0, c.components[2] * 100.0, c.components[3] * 100.0));
                }
            }
        }
        // Hairlines.
        if let (Some((limit, sev)), Some(w)) = (p.hairline, o.line_width) {
            if o.stroke.is_some() && w < limit {
                out.add(Check::Hairline, sev, Some(page), at, id, format!("{:?} stroke {w:.3} pt wide (below {limit} pt)", o.kind));
            }
        }
        // Transparency.
        if let Some(sev) = p.transparency {
            let t = o.opacity < 1.0 || o.blend_mode != hayro_interpret::BlendMode::Normal || o.soft_mask || o.kind == ObjectKind::Form;
            if t && o.kind != ObjectKind::Annotation {
                out.add(Check::Transparency, sev, Some(page), at, id, format!("{:?} with opacity {:.0} %, blend mode {:?}{}", o.kind, o.opacity * 100.0, o.blend_mode, if o.soft_mask { ", soft mask" } else { "" }));
            }
        }
    }
}

/// Areas of a page over the ink limit: blocks of `BLOCK` pixels over it,
/// merged row by row (at most `MAX_AREAS`).
fn hot_areas(s: &super::sep::Separations, limit: f32) -> Vec<(Rect, f32)> {
    const BLOCK: usize = 8;
    const MAX_AREAS: usize = 20;
    let (w, h) = (s.width as usize, s.height as usize);
    let lim = (limit / 100.0 * 255.0) as u32;
    let (bw, bh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
    let mut hot = vec![0u32; bw * bh];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let t: u32 = s.planes.iter().map(|p| p[i] as u32).sum();
            if t > lim {
                let b = &mut hot[(y / BLOCK) * bw + x / BLOCK];
                *b = (*b).max(t);
            }
        }
    }
    // Rectangles: runs of hot blocks in a row, extended down while the
    // run below matches.
    let mut rects: Vec<(usize, usize, usize, usize, u32)> = Vec::new();
    for by in 0..bh {
        let mut bx = 0;
        while bx < bw {
            if hot[by * bw + bx] == 0 {
                bx += 1;
                continue;
            }
            let x0 = bx;
            let mut m = 0;
            while bx < bw && hot[by * bw + bx] > 0 {
                m = m.max(hot[by * bw + bx]);
                bx += 1;
            }
            if let Some(r) = rects.iter_mut().find(|r| r.3 == by && r.0 <= bx && x0 <= r.2) {
                r.0 = r.0.min(x0);
                r.2 = r.2.max(bx);
                r.3 = by + 1;
                r.4 = r.4.max(m);
            } else {
                rects.push((x0, by, bx, by + 1, m));
            }
        }
    }
    rects.sort_by(|a, b| b.4.cmp(&a.4));
    rects.truncate(MAX_AREAS);
    rects
        .into_iter()
        .map(|(x0, y0, x1, y1, m)| {
            let px = |v: usize| v as f64 * BLOCK as f64 / s.scale;
            let r = Rect::new(s.region.x0 + px(x0), s.region.y0 + px(y0), s.region.x0 + px(x1), s.region.y0 + px(y1));
            (r.intersect(s.region), m as f32 * 100.0 / 255.0)
        })
        .collect()
}

impl Document {
    /// Check the document against `profile`. Interprets every page (and
    /// separates it coarsely when the ink limit is checked); `progress` is
    /// called with the partial report after each page, `cancel` polled
    /// between pages. For a background thread.
    pub fn preflight(&self, profile: &PreflightProfile, progress: &dyn Fn(&PreflightReport), cancel: &dyn Fn() -> bool) -> PreflightReport {
        let p = profile;
        let mut out = Out { findings: Vec::new(), counts: Default::default() };
        let n = self.page_count();
        let info = self.print_info(&|_| {}, cancel);
        self.document_checks(p, &info, &mut out);
        let mut report = PreflightReport { profile: p.name.clone(), pages_total: n, ..Default::default() };
        let mut cache = SepCache::new();
        let first: Option<Geometry> = info.geometry.first().copied();
        for i in 0..n {
            if cancel() {
                report.cancelled = true;
                break;
            }
            if let Ok(objects) = self.record_objects(i) {
                let objs: Vec<&HitObject> = objects.all().collect();
                page_checks(p, i, &objs, &mut out);
            }
            if let Some(b) = self.page_boxes(i) {
                let g = b.geometry();
                if let Some(sev) = p.trim_box_missing {
                    if !g.trim_set {
                        out.add(Check::TrimBox, sev, Some(i), None, None, "no TrimBox (the CropBox is the final size)".into());
                    }
                }
                if let Some((mm, sev)) = p.min_bleed_mm {
                    if g.min_bleed() + Geometry::EPS_MM < mm {
                        let [l, t, r, bo] = g.bleed_mm;
                        out.add(Check::Bleed, sev, Some(i), Some(b.get(BoxKind::Bleed).rect), None, format!("bleed {l:.1} / {t:.1} / {r:.1} / {bo:.1} mm (left, top, right, bottom), below {mm} mm"));
                    }
                }
                if let Some(sev) = p.trim_outside_media {
                    let (t, m) = (b.get(BoxKind::Trim).rect, b.get(BoxKind::Media).rect);
                    let e = 0.01;
                    if t.x0 < m.x0 - e || t.y0 < m.y0 - e || t.x1 > m.x1 + e || t.y1 > m.y1 + e {
                        out.add(Check::TrimOutsideMedia, sev, Some(i), Some(t), None, "the TrimBox reaches outside the MediaBox".into());
                    }
                }
                if let (Some(sev), Some(f)) = (p.page_size_mixed, first) {
                    let near = |a: f64, b: f64| (a - b).abs() <= 0.5;
                    if !(near(g.trim_mm.0, f.trim_mm.0) && near(g.trim_mm.1, f.trim_mm.1)) && i > 0 {
                        let rotated = near(g.trim_mm.0, f.trim_mm.1) && near(g.trim_mm.1, f.trim_mm.0);
                        out.add(
                            Check::PageSize,
                            sev,
                            Some(i),
                            None,
                            None,
                            if rotated {
                                format!("orientation differs from page 1 ({:.1} x {:.1} mm)", g.trim_mm.0, g.trim_mm.1)
                            } else {
                                format!("final size {:.1} x {:.1} mm differs from page 1 ({:.1} x {:.1} mm)", g.trim_mm.0, g.trim_mm.1, f.trim_mm.0, f.trim_mm.1)
                            },
                        );
                    }
                }
            }
            if let Some((limit, sev)) = p.max_tac {
                let size = self.page_size(i);
                let req = SepRequest { page: i, region: Rect::new(0.0, 0.0, size.width, size.height), scale: p.tac_scale, max_pixels: 4 << 20 };
                if let Ok(s) = self.separations(&req, &mut cache, cancel) {
                    if s.max_tac() > limit + 0.5 {
                        for (r, m) in hot_areas(&s, limit) {
                            out.add(Check::TotalInk, sev, Some(i), Some(r), None, format!("total ink {m:.0} % (limit {limit:.0} %)"));
                        }
                    }
                }
            }
            report.pages_checked = i + 1;
            report.findings = out.findings.clone();
            progress(&report);
        }
        report.findings = out.finish();
        report
    }

    fn document_checks(&self, p: &PreflightProfile, info: &super::info::PrintInfo, out: &mut Out) {
        for f in &info.fonts {
            if let Some(sev) = p.fonts_not_embedded {
                if !f.embedded {
                    out.add(Check::FontNotEmbedded, sev, Some(f.first_page), None, None, format!("font {} ({}) is not embedded", f.name, f.subtype));
                }
            }
            if let Some(sev) = p.type3_fonts {
                if f.subtype == "Type3" {
                    out.add(Check::Type3Font, sev, Some(f.first_page), None, None, format!("Type 3 font {}", f.name));
                }
            }
        }
        if let Some((max, sev)) = p.max_spots {
            if info.spot_colors.len() > max {
                out.add(Check::SpotCount, sev, None, None, None, format!("{} spot colours ({}), at most {max}", info.spot_colors.len(), info.spot_colors.join(", ")));
            }
        }
        if let Some(sev) = p.similar_spot_names {
            let s = &info.spot_colors;
            for i in 0..s.len() {
                for j in i + 1..s.len() {
                    if spot_key(&s[i]) == spot_key(&s[j]) {
                        out.add(Check::SpotNames, sev, None, None, None, format!("spot colours \"{}\" and \"{}\" look like the same ink", s[i], s[j]));
                    }
                }
            }
        }
        if let Some(sev) = p.output_intent_missing {
            let cmyk = info.output_intents.iter().any(|o| o.profile.as_ref().is_some_and(|pr| pr.color_space == "CMYK"));
            if info.output_intents.is_empty() {
                out.add(Check::OutputIntent, sev, None, None, None, "no output intent".into());
            } else if !cmyk && p.require_cmyk.is_some() {
                out.add(Check::OutputIntent, sev, None, None, None, "no output intent with a CMYK profile".into());
            }
        }
        if let Some((cond, sev)) = &p.output_condition {
            let want = cond.to_lowercase();
            let ok = info.output_intents.iter().any(|o| {
                [&o.condition_identifier, &o.condition, &o.info].iter().any(|t| t.as_ref().is_some_and(|t| t.to_lowercase().contains(&want)))
                    || o.profile.as_ref().and_then(|pr| pr.description.as_ref()).is_some_and(|d| d.to_lowercase().contains(&want))
            });
            if !ok {
                out.add(Check::OutputIntent, *sev, None, None, None, format!("the output intent is not for \"{cond}\""));
            }
        }
        let xref = self.pdf.xref();
        let catalog = xref.get::<Dict<'_>>(xref.root_id());
        let names = catalog.as_ref().and_then(|c| c.get::<Dict<'_>>(b"Names"));
        if let Some(sev) = p.form_fields {
            let fields = catalog.as_ref().and_then(|c| c.get::<Dict<'_>>(b"AcroForm")).and_then(|a| a.get::<Array<'_>>(b"Fields")).map_or(0, |f| f.iter::<Object<'_>>().count());
            if fields > 0 {
                out.add(Check::FormFields, sev, None, None, None, format!("{fields} form fields"));
            }
        }
        let mut js = names.as_ref().is_some_and(|n| n.contains_key(b"JavaScript"));
        js |= catalog.as_ref().and_then(|c| c.get::<Dict<'_>>(b"OpenAction")).is_some_and(|a| is_js(&a));
        js |= catalog.as_ref().is_some_and(|c| c.contains_key(b"AA"));
        if let Some(sev) = p.embedded_files {
            if names.as_ref().is_some_and(|n| n.contains_key(b"EmbeddedFiles")) {
                out.add(Check::EmbeddedFiles, sev, None, None, None, "embedded files".into());
            }
        }
        if let Some(sev) = p.layers {
            let n = catalog.as_ref().and_then(|c| c.get::<Dict<'_>>(b"OCProperties")).and_then(|o| o.get::<Array<'_>>(b"OCGs")).map_or(0, |a| a.iter::<Object<'_>>().count());
            if n > 0 {
                out.add(Check::Layers, sev, None, None, None, format!("{n} layers (optional content groups)"));
            }
        }
        // Annotations per page.
        let t_annots = |i: usize| -> Vec<(String, Rect, bool, bool)> {
            let pages = self.pdf.pages();
            let Some(page) = pages.get(i) else { return Vec::new() };
            let t = crate::page_transform(page);
            let Some(a) = page.raw().get::<Array<'_>>(b"Annots") else { return Vec::new() };
            a.iter::<Dict<'_>>()
                .map(|d| {
                    let sub = d.get::<Name<'_>>(b"Subtype").map(|n| n.as_str().to_owned()).unwrap_or_default();
                    let r: Vec<f64> = d.get::<Array<'_>>(b"Rect").map(|a| a.iter::<f64>().collect()).unwrap_or_default();
                    let rect = if r.len() >= 4 { t.transform_rect_bbox(Rect::new(r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3]))) } else { Rect::ZERO };
                    let js = d.get::<Dict<'_>>(b"A").is_some_and(|a| is_js(&a)) || d.contains_key(b"AA");
                    (sub.clone(), rect, js, sub == "FileAttachment")
                })
                .collect()
        };
        for i in 0..self.page_count() {
            for (sub, rect, ajs, file) in t_annots(i) {
                js |= ajs;
                if let Some(sev) = p.annotations {
                    if sub != "Link" && sub != "Widget" && sub != "PrinterMark" && sub != "TrapNet" {
                        out.add(Check::Annotations, sev, Some(i), Some(rect), None, format!("{sub} annotation"));
                    }
                }
                if let (Some(sev), true) = (p.embedded_files, file) {
                    out.add(Check::EmbeddedFiles, sev, Some(i), Some(rect), None, "file attachment annotation".into());
                }
            }
        }
        if let (Some(sev), true) = (p.javascript, js) {
            out.add(Check::JavaScript, sev, None, None, None, "JavaScript (document, open or annotation actions)".into());
        }
    }
}

fn is_js(a: &Dict<'_>) -> bool {
    a.get::<Name<'_>>(b"S").is_some_and(|n| n.as_str() == "JavaScript")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prepress::tests::{page_pdf, stream};
    use crate::prepress::testdoc::print_pdf;
    use std::sync::Arc;

    #[test]
    fn profiles_round_trip_through_text() {
        for p in PreflightProfile::builtin() {
            let t = p.to_text();
            let back = PreflightProfile::from_text(&t).unwrap();
            assert_eq!(back, p, "{t}");
        }
        let p = PreflightProfile::from_text("# mine\nname = Mine\nhairline = 0.2 error\nlayers = warning\nmax_tac = off\n").unwrap();
        assert_eq!(p.name, "Mine");
        assert_eq!(p.hairline, Some((0.2, Severity::Error)));
        assert_eq!(p.layers, Some(Severity::Warning));
        assert!(p.max_tac.is_none() && p.transparency.is_none());
        assert!(PreflightProfile::from_text("bogus = 1 error").unwrap_err().contains("line 1"));
        assert!(PreflightProfile::from_text("hairline = thin error").is_err());
    }

    #[test]
    fn spot_name_keys() {
        assert_eq!(spot_key("PANTONE 485 C"), spot_key("Pantone 485C"));
        assert_eq!(spot_key("PANTONE 485 CVC"), spot_key("pantone485 c"));
        assert_ne!(spot_key("PANTONE 485 C"), spot_key("PANTONE 486 C"));
    }

    #[test]
    fn the_print_test_document() {
        let d = Document::from_bytes(Arc::new(print_pdf())).unwrap();
        let mut p = PreflightProfile::pdfx_1a();
        p.max_tac = Some((300.0, Severity::Warning));
        let calls = std::cell::Cell::new(0);
        let r = d.preflight(&p, &|_| calls.set(calls.get() + 1), &|| false);
        assert_eq!(calls.get(), 2);
        assert_eq!((r.pages_checked, r.pages_total), (2, 2));
        let has = |c: Check, page: Option<usize>| r.findings.iter().any(|f| f.check == c && f.page == page);
        // The 7.2 ppi image, the RGB square, the unembedded Helvetica.
        assert!(has(Check::ImageResolution, Some(0)), "{}", r.to_text());
        assert!(has(Check::ColorSpace, Some(0)));
        assert!(has(Check::FontNotEmbedded, Some(0)));
        // Page 2: no TrimBox, no bleed, another size.
        assert!(has(Check::TrimBox, Some(1)) && has(Check::Bleed, Some(1)) && has(Check::PageSize, Some(1)));
        assert!(!has(Check::TrimBox, Some(0)));
        // The rich black square (320 %) over 300 %, located there.
        let tac = r.findings.iter().find(|f| f.check == Check::TotalInk).expect("total ink");
        let b = tac.bbox.unwrap();
        let c = pdfrust_core::kurbo::Point::new(20.0 + 20.0 - 5.0, 395.0 - (230.0 + 20.0));
        assert!(b.inflate(4.0, 4.0).contains(c), "{b:?}");
        assert!(!r.passed());
        let text = r.to_text();
        assert!(text.starts_with("Preflight: PDF/X-1a") && text.contains("[ERROR] page 1 font_not_embedded"), "{text}");
    }

    #[test]
    fn content_checks() {
        let d = page_pdf(
            "/ExtGState << /OP << /OP true /op true /OPM 1 >> /T << /ca 0.5 >> >> /Font << /F 5 0 R >>",
            "q /OP gs 0 0 0 0 k 0 0 10 10 re f Q \
             BT /F 8 Tf 0 0 0 1 k 10 50 Td (black) Tj ET \
             BT /F 8 Tf 0.6 0.5 0.4 1 k 10 70 Td (rich) Tj ET \
             0.1 w 0 0 0 1 K 0 90 m 100 90 l S \
             q /T gs 0 0 0 1 k 50 0 10 10 re f Q",
            &[b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec()],
        );
        let r = d.preflight(&PreflightProfile::pdfx_1a(), &|_| {}, &|| false);
        let has = |c: Check| r.findings.iter().any(|f| f.check == c);
        for c in [Check::WhiteOverprint, Check::BlackTextOverprint, Check::RichBlackText, Check::Hairline, Check::Transparency] {
            assert!(has(c), "{c:?}: {}", r.to_text());
        }
        let w = r.findings.iter().find(|f| f.check == Check::WhiteOverprint).unwrap();
        assert!(w.bbox.unwrap().contains(pdfrust_core::kurbo::Point::new(5.0, 95.0)) && w.object.is_some());
        // Office: none of that matters.
        let r = d.preflight(&PreflightProfile::office(), &|_| {}, &|| false);
        assert!(r.findings.iter().all(|f| f.check == Check::FontNotEmbedded || f.check == Check::Hairline), "{}", r.to_text());
    }

    #[test]
    fn document_features() {
        let objs = vec![
            b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] >> /Names << /JavaScript << /Names [] >> /EmbeddedFiles << /Names [] >> >> /OCProperties << /OCGs [7 0 R] /D << >> >> >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Annots [5 0 R 6 0 R] >>".to_vec(),
            stream("", b""),
            b"<< /Type /Annot /Subtype /Text /Rect [10 10 20 20] >>".to_vec(),
            b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (f) /Rect [30 30 40 40] >>".to_vec(),
            b"<< /Type /OCG /Name (L) >>".to_vec(),
        ];
        let d = Document::from_bytes(Arc::new(crate::prepress::tests::raw_pdf(&objs))).unwrap();
        let r = d.preflight(&PreflightProfile::pdfx_4(), &|_| {}, &|| false);
        let has = |c: Check| r.findings.iter().any(|f| f.check == c);
        for c in [Check::FormFields, Check::JavaScript, Check::EmbeddedFiles, Check::Layers, Check::Annotations, Check::OutputIntent] {
            assert!(has(c), "{c:?}: {}", r.to_text());
        }
        let a = r.findings.iter().find(|f| f.check == Check::Annotations).unwrap();
        assert_eq!(a.page, Some(0));
        assert_eq!(r.findings.iter().filter(|f| f.check == Check::Annotations).count(), 1, "widgets are form fields");
    }
}
