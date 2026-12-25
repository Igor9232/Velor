//! Properties of annotations: what a tool draws with ([`Props`], per tool,
//! with defaults the user can make their own), which properties a tool or
//! an annotation has ([`Caps`]), the edits a change makes
//! ([`edits_for_change`]), the stored annotation settings (author, the
//! measuring scale, the tools' defaults: `annotations.txt` next to
//! `settings.txt`), and the compact property bar shown under the
//! annotation toolbar for the active tool or the selection.

use std::path::PathBuf;
use std::sync::Mutex;

use egui::{Button, Color32, CornerRadius, Popup, RichText, Sense, Stroke, Vec2};
use pdfrust_annot::{
    AnnotEdit, Annotation, Border, BorderStyle, FontFamily, LineEnding, LinkStyle, MeasureScale, RedactStyle, Subtype, TextStyle, COLORS,
};

use crate::annot_text::T;
use crate::edit::{EditAction, Tool};
use crate::l10n::Text;
use crate::theme::{ACCENT, HOVER, RADIUS, TEXT, TEXT_DIM};

/// What a tool draws with.
#[derive(Debug, Clone, PartialEq)]
pub struct Props {
    /// Line, border or markup colour (a typewriter's: its text colour).
    pub color: [f32; 3],
    /// Fill (`None`: none).
    pub fill: Option<[f32; 3]>,
    pub opacity: f32,
    /// Line or border width, points.
    pub width: f64,
    pub dashed: bool,
    /// Dash length, points.
    pub dash: f64,
    /// Cloudy border intensity (0: not cloudy).
    pub cloud: f64,
    /// Line endings (start, end).
    pub endings: [LineEnding; 2],
    pub text: TextStyle,
}

impl Default for Props {
    fn default() -> Self {
        Props {
            color: COLORS[4],
            fill: None,
            opacity: 1.0,
            width: 1.0,
            dashed: false,
            dash: 3.0,
            cloud: 0.0,
            endings: [LineEnding::None; 2],
            text: TextStyle::default(),
        }
    }
}

impl Props {
    pub fn border(&self) -> Border {
        Border {
            width: self.width.max(0.0),
            style: if self.dashed { BorderStyle::Dashed } else { BorderStyle::Solid },
            dash: vec![self.dash.max(0.5)],
            cloudy: (self.cloud > 0.0).then_some(self.cloud.clamp(0.0, 2.0)),
        }
    }

    /// The properties `a` has (as the property bar shows them).
    pub fn from_annotation(a: &Annotation) -> Props {
        let typewriter = is_typewriter(a);
        let text = a.text.unwrap_or_default();
        let color = match a.subtype {
            _ if typewriter => text.color,
            Subtype::Redact => a.redact.as_ref().map_or([0.9, 0.1, 0.1], |r| r.outline),
            Subtype::Link => a.link_style.map_or([0.0, 0.0, 1.0], |l| l.color),
            _ => a.color.unwrap_or([0.0, 0.0, 0.0]),
        };
        let fill = match a.subtype {
            Subtype::Redact => a.redact.as_ref().and_then(|r| r.interior),
            _ => a.interior,
        };
        let (width, dashed) = match a.subtype {
            Subtype::Link => a.link_style.map_or((0.0, false), |l| (l.width, l.dashed)),
            _ => (a.border.width, a.border.style == BorderStyle::Dashed),
        };
        Props {
            color,
            fill,
            opacity: a.opacity,
            width,
            dashed,
            dash: a.border.dash.first().copied().unwrap_or(3.0),
            cloud: a.border.cloudy.unwrap_or(0.0),
            endings: a.endings,
            text,
        }
    }
}

fn is_typewriter(a: &Annotation) -> bool {
    a.subtype == Subtype::FreeText && a.intent.as_deref() == Some("FreeTextTypeWriter")
}

/// The built-in properties of a tool.
pub fn builtin_props(t: Tool) -> Props {
    let base = Props::default();
    match t {
        Tool::Highlight | Tool::Note => Props { color: COLORS[0], ..base },
        Tool::Underline | Tool::Caret | Tool::Replace => Props { color: COLORS[2], ..base },
        Tool::Squiggly => Props { color: COLORS[1], ..base },
        Tool::StrikeOut => Props { color: COLORS[4], ..base },
        Tool::Ink => Props { color: COLORS[2], width: 2.0, ..base },
        Tool::Arrow => Props { endings: [LineEnding::None, LineEnding::OpenArrow], ..base },
        Tool::Cloud => Props { cloud: 1.0, ..base },
        Tool::Distance => Props { color: [0.0, 0.45, 0.8], endings: [LineEnding::OpenArrow; 2], ..base },
        Tool::Perimeter | Tool::Area => Props { color: [0.0, 0.45, 0.8], ..base },
        Tool::TextBox => Props { color: [0.25, 0.25, 0.25], fill: Some([1.0, 1.0, 1.0]), ..base },
        Tool::Callout => Props { color: [0.25, 0.25, 0.25], fill: Some([1.0, 1.0, 1.0]), endings: [LineEnding::None, LineEnding::OpenArrow], ..base },
        Tool::Typewriter => Props { color: [0.0, 0.0, 0.0], width: 0.0, ..base },
        Tool::Signature => Props { color: [0.05, 0.12, 0.45], ..base },
        Tool::Redact => Props { color: [0.9, 0.1, 0.1], fill: Some([0.0, 0.0, 0.0]), ..base },
        Tool::Link => Props { color: [0.0, 0.0, 1.0], width: 0.0, ..base },
        _ => base,
    }
}

/// A tool's properties: the user's default, else the built-in one.
pub fn default_props(t: Tool) -> Props {
    saved_default(t).unwrap_or_else(|| builtin_props(t))
}

/// Which properties apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Caps {
    pub color: bool,
    pub fill: bool,
    pub opacity: bool,
    /// Width and dash.
    pub border: bool,
    pub cloud: bool,
    /// Both line endings.
    pub endings: bool,
    /// Only the end (callouts).
    pub end_only: bool,
    pub text: bool,
}

impl Caps {
    #[cfg(test)]
    pub fn any(&self) -> bool {
        self.color || self.fill || self.opacity || self.border || self.endings || self.text
    }
}

const MARK: Caps = Caps { color: true, fill: false, opacity: true, border: false, cloud: false, endings: false, end_only: false, text: false };

pub fn caps_for_tool(t: Tool) -> Caps {
    let shape = Caps { color: true, fill: true, opacity: true, border: true, cloud: true, ..Caps::default() };
    let line = Caps { color: true, opacity: true, border: true, endings: true, ..Caps::default() };
    match t {
        Tool::None => Caps::default(),
        Tool::Highlight | Tool::Underline | Tool::StrikeOut | Tool::Squiggly | Tool::Caret | Tool::Replace | Tool::Note => MARK,
        Tool::Ink => Caps { border: true, ..MARK },
        Tool::Line | Tool::Arrow | Tool::Distance | Tool::Polyline | Tool::Perimeter => line,
        Tool::Rect | Tool::Ellipse | Tool::Polygon | Tool::Cloud | Tool::Area => shape,
        Tool::TextBox => Caps { cloud: false, text: true, ..shape },
        Tool::Callout => Caps { cloud: false, text: true, end_only: true, ..shape },
        Tool::Typewriter => Caps { opacity: true, text: true, ..Caps::default() },
        Tool::Stamp => Caps { opacity: true, ..Caps::default() },
        Tool::Signature => MARK,
        Tool::Redact => Caps { color: true, fill: true, ..Caps::default() },
        Tool::Link => Caps { color: true, border: true, ..Caps::default() },
    }
}

pub fn caps_for_annotation(a: &Annotation) -> Caps {
    match a.subtype {
        Subtype::FreeText if is_typewriter(a) => caps_for_tool(Tool::Typewriter),
        Subtype::FreeText if !a.callout.is_empty() => caps_for_tool(Tool::Callout),
        Subtype::Stamp if a.stamp.is_none() && a.icon.as_deref() == Some("Signature") => MARK,
        _ => tool_of_annotation(a).map_or(Caps { opacity: true, ..Caps::default() }, caps_for_tool),
    }
}

/// The tool that makes annotations like `a` (for "make these the
/// defaults").
pub fn tool_of_annotation(a: &Annotation) -> Option<Tool> {
    let measured = a.measure.is_some();
    Some(match a.subtype {
        Subtype::Text => Tool::Note,
        Subtype::Highlight => Tool::Highlight,
        Subtype::Underline => Tool::Underline,
        Subtype::StrikeOut => Tool::StrikeOut,
        Subtype::Squiggly => Tool::Squiggly,
        Subtype::Caret => Tool::Caret,
        Subtype::Ink => Tool::Ink,
        Subtype::Line if measured => Tool::Distance,
        Subtype::Line if a.endings.iter().any(|e| *e != LineEnding::None) => Tool::Arrow,
        Subtype::Line => Tool::Line,
        Subtype::Square => Tool::Rect,
        Subtype::Circle => Tool::Ellipse,
        Subtype::Polygon if measured => Tool::Area,
        Subtype::Polygon if a.border.cloudy.is_some() => Tool::Cloud,
        Subtype::Polygon => Tool::Polygon,
        Subtype::PolyLine if measured => Tool::Perimeter,
        Subtype::PolyLine => Tool::Polyline,
        Subtype::FreeText if is_typewriter(a) => Tool::Typewriter,
        Subtype::FreeText if !a.callout.is_empty() => Tool::Callout,
        Subtype::FreeText => Tool::TextBox,
        Subtype::Stamp if a.icon.as_deref() == Some("Signature") => Tool::Signature,
        Subtype::Stamp => Tool::Stamp,
        Subtype::Redact => Tool::Redact,
        Subtype::Link => Tool::Link,
        _ => return None,
    })
}

/// One change made in the property bar.
#[derive(Debug, Clone, PartialEq)]
pub enum PropChange {
    Color([f32; 3]),
    Fill(Option<[f32; 3]>),
    Opacity(f32),
    /// Width, dash, cloudiness.
    Border { width: f64, dashed: bool, dash: f64, cloud: f64 },
    Endings([LineEnding; 2]),
    Text(TextStyle),
    Author(String),
    Subject(String),
}

impl PropChange {
    /// Which property it is (changes of the same one in a row are one
    /// undo step).
    pub fn field(&self) -> u8 {
        match self {
            PropChange::Color(_) => 1,
            PropChange::Fill(_) => 2,
            PropChange::Opacity(_) => 3,
            PropChange::Border { .. } => 4,
            PropChange::Endings(_) => 5,
            PropChange::Text(_) => 6,
            PropChange::Author(_) => 7,
            PropChange::Subject(_) => 8,
        }
    }

    pub fn apply(&self, p: &mut Props) {
        match self {
            PropChange::Color(c) => p.color = *c,
            PropChange::Fill(f) => p.fill = *f,
            PropChange::Opacity(o) => p.opacity = o.clamp(0.05, 1.0),
            PropChange::Border { width, dashed, dash, cloud } => {
                p.width = *width;
                p.dashed = *dashed;
                p.dash = *dash;
                p.cloud = *cloud;
            }
            PropChange::Endings(e) => p.endings = *e,
            PropChange::Text(t) => p.text = *t,
            PropChange::Author(_) | PropChange::Subject(_) => {}
        }
    }
}

/// The changes between two sets of properties.
pub fn diff(old: &Props, new: &Props) -> Vec<PropChange> {
    let mut out = Vec::new();
    if old.color != new.color {
        out.push(PropChange::Color(new.color));
    }
    if old.fill != new.fill {
        out.push(PropChange::Fill(new.fill));
    }
    if (old.opacity - new.opacity).abs() > 1e-4 {
        out.push(PropChange::Opacity(new.opacity));
    }
    if old.width != new.width || old.dashed != new.dashed || old.dash != new.dash || old.cloud != new.cloud {
        out.push(PropChange::Border { width: new.width, dashed: new.dashed, dash: new.dash, cloud: new.cloud });
    }
    if old.endings != new.endings {
        out.push(PropChange::Endings(new.endings));
    }
    if old.text != new.text {
        out.push(PropChange::Text(new.text));
    }
    out
}

/// The edits that make change `c` to annotation `a` (none where it does
/// not apply).
pub fn edits_for_change(a: &Annotation, c: &PropChange) -> Vec<AnnotEdit> {
    let caps = caps_for_annotation(a);
    let redact = || a.redact.clone().unwrap_or_else(RedactStyle::default);
    let link = || a.link_style.unwrap_or_else(LinkStyle::default);
    match c {
        PropChange::Color(col) if caps.color || is_typewriter(a) => match a.subtype {
            _ if is_typewriter(a) => vec![AnnotEdit::TextColor(*col)],
            Subtype::Redact => vec![AnnotEdit::Redact(RedactStyle { outline: *col, ..redact() })],
            Subtype::Link => vec![AnnotEdit::LinkStyle(LinkStyle { color: *col, ..link() })],
            _ => vec![AnnotEdit::Color(Some(*col))],
        },
        PropChange::Fill(f) if caps.fill => match a.subtype {
            Subtype::Redact => vec![AnnotEdit::Redact(RedactStyle { interior: *f, ..redact() })],
            _ => vec![AnnotEdit::Interior(*f)],
        },
        PropChange::Opacity(o) if caps.opacity => vec![AnnotEdit::Opacity(*o)],
        PropChange::Border { width, dashed, dash, cloud } if caps.border => match a.subtype {
            Subtype::Link => vec![AnnotEdit::LinkStyle(LinkStyle { width: *width, dashed: *dashed, ..link() })],
            _ => {
                let p = Props { width: *width, dashed: *dashed, dash: *dash, cloud: if caps.cloud { *cloud } else { 0.0 }, ..Props::default() };
                let mut b = p.border();
                if !caps.cloud {
                    b.cloudy = a.border.cloudy;
                }
                vec![AnnotEdit::Border(b)]
            }
        },
        PropChange::Endings(e) if caps.endings => vec![AnnotEdit::LineEndings(e[0], e[1])],
        PropChange::Endings(e) if caps.end_only => vec![AnnotEdit::LineEndings(LineEnding::None, e[1])],
        PropChange::Text(t) if caps.text => vec![AnnotEdit::TextStyle(*t)],
        PropChange::Author(s) if a.subtype.is_markup() => vec![AnnotEdit::Author(s.clone())],
        PropChange::Subject(s) if a.subtype.is_markup() => vec![AnnotEdit::Subject(s.clone())],
        _ => Vec::new(),
    }
}

// ------------------------------------------------------------- settings

/// The stored annotation settings.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AnnotSettings {
    /// The author annotations are signed with (empty: the Windows user's name).
    pub author: String,
    /// Measuring: real units per millimetre of paper, and the unit.
    pub scale_real: f64,
    pub scale_unit: String,
    /// Tools whose properties the user made the default.
    pub defaults: Vec<(Tool, Props)>,
}

fn hex(c: [f32; 3]) -> String {
    format!("{:02x}{:02x}{:02x}", (c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8)
}

fn parse_hex(s: &str) -> Option<[f32; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let v = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok().map(|b| b as f32 / 255.0);
    Some([v(0)?, v(2)?, v(4)?])
}

fn family_code(f: FontFamily) -> &'static str {
    match f {
        FontFamily::Helvetica => "helvetica",
        FontFamily::Times => "times",
        FontFamily::Courier => "courier",
    }
}

/// One tool's properties as a settings value.
pub fn format_props(p: &Props) -> String {
    let t = &p.text;
    format!(
        "c={};f={};o={};w={};ds={};dl={};cl={};le={},{};ff={};fs={};b={};i={};tc={};al={}",
        hex(p.color),
        p.fill.map_or("-".to_string(), hex),
        p.opacity,
        p.width,
        u8::from(p.dashed),
        p.dash,
        p.cloud,
        p.endings[0].name(),
        p.endings[1].name(),
        family_code(t.family),
        t.size,
        u8::from(t.bold),
        u8::from(t.italic),
        hex(t.color),
        t.align.q()
    )
}

/// Properties from a settings value; what cannot be read stays as in `base`.
pub fn parse_props(s: &str, base: Props) -> Props {
    let mut p = base;
    for part in s.split(';') {
        let Some((k, v)) = part.split_once('=') else { continue };
        let v = v.trim();
        let num = || v.parse::<f64>().ok().filter(|x| x.is_finite());
        match k.trim() {
            "c" => p.color = parse_hex(v).unwrap_or(p.color),
            "f" => p.fill = if v == "-" { None } else { parse_hex(v).or(p.fill) },
            "o" => p.opacity = num().map_or(p.opacity, |x| x.clamp(0.05, 1.0) as f32),
            "w" => p.width = num().map_or(p.width, |x| x.clamp(0.0, 50.0)),
            "ds" => p.dashed = v == "1",
            "dl" => p.dash = num().map_or(p.dash, |x| x.clamp(0.5, 50.0)),
            "cl" => p.cloud = num().map_or(p.cloud, |x| x.clamp(0.0, 2.0)),
            "le" => {
                if let Some((a, b)) = v.split_once(',') {
                    p.endings = [LineEnding::from_name(a.trim().as_bytes()), LineEnding::from_name(b.trim().as_bytes())];
                }
            }
            "ff" => {
                p.text.family = match v {
                    "times" => FontFamily::Times,
                    "courier" => FontFamily::Courier,
                    "helvetica" => FontFamily::Helvetica,
                    _ => p.text.family,
                }
            }
            "fs" => p.text.size = num().map_or(p.text.size, |x| x.clamp(4.0, 144.0)),
            "b" => p.text.bold = v == "1",
            "i" => p.text.italic = v == "1",
            "tc" => p.text.color = parse_hex(v).unwrap_or(p.text.color),
            "al" => p.text.align = v.parse::<i64>().map_or(p.text.align, pdfrust_annot::Align::from_q),
            _ => {}
        }
    }
    p
}

impl AnnotSettings {
    pub fn format(&self) -> String {
        let mut s = String::from("# Velor annotation settings (key=value; a line that cannot be read means the default)\n");
        s.push_str(&format!("author={}\n", self.author.replace(['\n', '\r'], " ")));
        if self.scale_real > 0.0 {
            s.push_str(&format!("scale={};{}\n", self.scale_real, self.scale_unit));
        }
        for (t, p) in &self.defaults {
            s.push_str(&format!("tool.{}={}\n", crate::annot_tools::code(*t), format_props(p)));
        }
        s
    }

    pub fn parse(text: &str) -> Self {
        let mut s = AnnotSettings::default();
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.trim_start().starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let k = k.trim();
            if k == "author" {
                s.author = v.trim().to_owned();
            } else if k == "scale" {
                if let Some((r, u)) = v.split_once(';') {
                    if let Ok(r) = r.trim().parse::<f64>() {
                        if r.is_finite() && r > 0.0 && !u.trim().is_empty() {
                            s.scale_real = r;
                            s.scale_unit = u.trim().to_owned();
                        }
                    }
                }
            } else if let Some(name) = k.strip_prefix("tool.") {
                if let Some(t) = crate::annot_tools::from_code(name).filter(|t| *t != Tool::None) {
                    let p = parse_props(v, builtin_props(t));
                    s.defaults.retain(|(x, _)| *x != t);
                    s.defaults.push((t, p));
                }
            }
        }
        s
    }
}

static STATE: Mutex<Option<AnnotSettings>> = Mutex::new(None);

fn settings_path() -> Option<PathBuf> {
    if !crate::settings::persists() {
        return None;
    }
    Some(crate::previews::data_root()?.join("annotations.txt"))
}

fn with<R>(f: impl FnOnce(&mut AnnotSettings) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = g.get_or_insert_with(|| settings_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| AnnotSettings::parse(&t)).unwrap_or_default());
    f(s)
}

fn update(f: impl FnOnce(&mut AnnotSettings)) {
    let text = with(|s| {
        f(s);
        s.format()
    });
    if let Some(path) = settings_path() {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension(format!("tmp{}", std::process::id()));
            std::fs::write(&tmp, &text)?;
            std::fs::rename(&tmp, &path).inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })
        };
        if let Err(e) = write() {
            log::warn!("could not save the annotation settings {}: {e}", path.display());
        }
    }
}

/// The author new annotations are signed with.
pub fn author() -> String {
    let a = with(|s| s.author.clone());
    if a.trim().is_empty() {
        system_display_name()
    } else {
        a
    }
}

/// The author as set (empty: the Windows user's name).
pub fn author_setting() -> String {
    with(|s| s.author.clone())
}

pub fn set_author(name: &str) {
    let name = name.trim().to_owned();
    update(|s| s.author = name);
}

/// The measuring scale: real units per millimetre of paper (1:1 in mm by
/// default).
pub fn scale() -> (f64, String) {
    with(|s| if s.scale_real > 0.0 && !s.scale_unit.is_empty() { (s.scale_real, s.scale_unit.clone()) } else { (1.0, "mm".into()) })
}

pub fn measure_scale() -> MeasureScale {
    let (r, u) = scale();
    let mut m = MeasureScale::per_mm(r, &u);
    m.decimal_comma = crate::l10n::lang() == crate::l10n::Lang::Hr;
    m
}

pub fn set_scale(real: f64, unit: &str) {
    if real.is_finite() && real > 0.0 && !unit.trim().is_empty() {
        let unit = unit.trim().to_owned();
        update(|s| {
            s.scale_real = real;
            s.scale_unit = unit;
        });
    }
}

pub fn saved_default(t: Tool) -> Option<Props> {
    with(|s| s.defaults.iter().find(|(x, _)| *x == t).map(|(_, p)| p.clone()))
}

pub fn save_default(t: Tool, p: &Props) {
    let p = p.clone();
    update(|s| {
        s.defaults.retain(|(x, _)| *x != t);
        s.defaults.push((t, p));
    });
}

/// Back to the built-in properties of `t`.
pub fn forget_default(t: Tool) {
    if saved_default(t).is_some() {
        update(|s| s.defaults.retain(|(x, _)| *x != t));
    }
}

/// The Windows user's display name ("Ana Horvat"), else the account name.
pub fn system_display_name() -> String {
    #[cfg(windows)]
    {
        #[link(name = "secur32")]
        extern "system" {
            fn GetUserNameExW(format: i32, name: *mut u16, size: *mut u32) -> u8;
        }
        const NAME_DISPLAY: i32 = 3;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` UTF-16 units; the call writes at most that.
        let ok = unsafe { GetUserNameExW(NAME_DISPLAY, buf.as_mut_ptr(), &mut len) } != 0;
        if ok && len > 0 && (len as usize) <= buf.len() {
            let s = String::from_utf16_lossy(&buf[..len as usize]);
            if !s.trim().is_empty() && std::env::var_os("PDFRUST_AUTHOR").is_none() {
                return s.trim().to_owned();
            }
        }
    }
    pdfrust_annot::user_name()
}

// ------------------------------------------------------------------ UI

/// Colours of the palette.
pub const PALETTE: [[f32; 3]; 10] = [
    COLORS[0],
    COLORS[1],
    COLORS[2],
    COLORS[3],
    COLORS[4],
    [1.0, 0.55, 0.1],
    [0.55, 0.3, 0.85],
    [0.0, 0.0, 0.0],
    [0.5, 0.5, 0.5],
    [1.0, 1.0, 1.0],
];

pub fn color32(c: [f32; 3]) -> Color32 {
    Color32::from_rgb((c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8)
}

/// A round colour swatch (a crossed one for "none").
fn swatch(ui: &mut egui::Ui, c: Option<[f32; 3]>, selected: bool, size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(RADIUS), *HOVER);
    }
    let r = size * 0.32;
    let p = ui.painter();
    match c {
        Some(c) => {
            p.circle_filled(rect.center(), r, color32(c));
            p.circle_stroke(rect.center(), r, Stroke::new(0.8, Color32::from_black_alpha(70)));
        }
        None => {
            p.circle_stroke(rect.center(), r, Stroke::new(1.0, *TEXT_DIM));
            p.line_segment([rect.center() + Vec2::new(-r * 0.7, r * 0.7), rect.center() + Vec2::new(r * 0.7, -r * 0.7)], Stroke::new(1.2, crate::theme::DANGER));
        }
    }
    if selected {
        p.circle_stroke(rect.center(), r + 2.5, Stroke::new(1.4, *TEXT));
    }
    // Named by its colour for screen readers (made only when asked for).
    let name = || match c {
        Some(c) => {
            let k = color32(c);
            format!("#{:02X}{:02X}{:02X}", k.r(), k.g(), k.b())
        }
        None => T::NoFill.get().to_owned(),
    };
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, name()));
    resp
}

/// A colour button with the palette (and a custom colour) in its popup.
/// `none`: offer "no colour" (fills).
fn color_button(ui: &mut egui::Ui, value: &mut Option<[f32; 3]>, none: bool, tip: &str) {
    let r = swatch(ui, *value, false, 24.0).on_hover_text(tip);
    crate::a11y::label(&r, egui::accesskit::Role::Button, tip);
    Popup::menu(&r).show(|ui| {
        ui.set_min_width(150.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(2.0);
            ui.set_max_width(140.0);
            for c in PALETTE {
                if swatch(ui, Some(c), *value == Some(c), 26.0).clicked() {
                    *value = Some(c);
                    ui.close();
                }
            }
            if none && swatch(ui, None, value.is_none(), 26.0).on_hover_text(T::NoFill.get()).clicked() {
                *value = None;
                ui.close();
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            let mut c = value.unwrap_or([1.0, 1.0, 1.0]);
            if ui.color_edit_button_rgb(&mut c).changed() {
                *value = Some(c);
            }
            ui.label(RichText::new(T::CustomColor.get()).color(*TEXT_DIM));
        });
    });
}

fn ending_label(e: LineEnding) -> &'static str {
    match e {
        LineEnding::None => T::EndNone.get(),
        LineEnding::Square => T::EndSquare.get(),
        LineEnding::Circle => T::EndCircle.get(),
        LineEnding::Diamond => T::EndDiamond.get(),
        LineEnding::OpenArrow => T::EndOpenArrow.get(),
        LineEnding::ClosedArrow => T::EndClosedArrow.get(),
        LineEnding::Butt => T::EndButt.get(),
        LineEnding::ROpenArrow => T::EndROpenArrow.get(),
        LineEnding::RClosedArrow => T::EndRClosedArrow.get(),
        LineEnding::Slash => T::EndSlash.get(),
    }
}

/// A small drawing of a line ending at the right end of `rect`
/// (mirrored for the start: `start`).
fn paint_ending(p: &egui::Painter, rect: egui::Rect, e: LineEnding, start: bool, color: Color32) {
    let y = rect.center().y;
    let (x0, x1) = (rect.left() + 4.0, rect.right() - 4.0);
    let (tip, tail) = if start { (x0, x1) } else { (x1, x0) };
    let s = Stroke::new(1.3, color);
    p.line_segment([egui::pos2(tail, y), egui::pos2(tip, y)], s);
    let dir = if start { 1.0 } else { -1.0 };
    let pt = |dx: f32, dy: f32| egui::pos2(tip + dx * dir, y + dy);
    match e {
        LineEnding::None => {}
        LineEnding::OpenArrow => {
            p.line(vec![pt(5.0, -3.5), pt(0.0, 0.0), pt(5.0, 3.5)], s);
        }
        LineEnding::ClosedArrow => {
            p.add(egui::Shape::convex_polygon(vec![pt(6.0, -3.5), pt(0.0, 0.0), pt(6.0, 3.5)], color, Stroke::NONE));
        }
        LineEnding::ROpenArrow => {
            p.line(vec![pt(0.0, -3.5), pt(5.0, 0.0), pt(0.0, 3.5)], s);
        }
        LineEnding::RClosedArrow => {
            p.add(egui::Shape::convex_polygon(vec![pt(0.0, -3.5), pt(6.0, 0.0), pt(0.0, 3.5)], color, Stroke::NONE));
        }
        LineEnding::Square => {
            p.rect_filled(egui::Rect::from_center_size(pt(2.5, 0.0), Vec2::splat(5.0)), CornerRadius::ZERO, color);
        }
        LineEnding::Circle => {
            p.circle_filled(pt(2.5, 0.0), 2.8, color);
        }
        LineEnding::Diamond => {
            p.add(egui::Shape::convex_polygon(vec![pt(0.0, 0.0), pt(3.0, -3.0), pt(6.0, 0.0), pt(3.0, 3.0)], color, Stroke::NONE));
        }
        LineEnding::Butt => {
            p.line_segment([pt(0.0, -4.0), pt(0.0, 4.0)], s);
        }
        LineEnding::Slash => {
            p.line_segment([pt(-2.5, 4.0), pt(2.5, -4.0)], s);
        }
    }
}

fn ending_button(ui: &mut egui::Ui, value: &mut LineEnding, start: bool, tip: &str) {
    let (rect, r) = ui.allocate_exact_size(Vec2::new(34.0, 24.0), Sense::click());
    if r.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(RADIUS), *HOVER);
    }
    paint_ending(ui.painter(), rect, *value, start, *TEXT);
    if crate::a11y::on(&r) {
        crate::a11y::label(&r, egui::accesskit::Role::Button, &format!("{tip}: {}", ending_label(*value)));
    }
    let r = r.on_hover_text(tip);
    Popup::menu(&r).show(|ui| {
        ui.set_min_width(190.0);
        for e in LineEnding::ALL {
            let resp = ui.add(Button::selectable(*value == e, ending_label(e)).min_size(Vec2::new(180.0, 22.0)));
            let icon = egui::Rect::from_min_size(egui::pos2(resp.rect.right() - 40.0, resp.rect.top()), Vec2::new(36.0, resp.rect.height()));
            paint_ending(ui.painter(), icon, e, start, *TEXT_DIM);
            if resp.clicked() {
                *value = e;
                ui.close();
            }
        }
    });
}

fn family_label(f: FontFamily) -> &'static str {
    match f {
        FontFamily::Helvetica => T::FontSans.get(),
        FontFamily::Times => T::FontSerif.get(),
        FontFamily::Courier => T::FontMono.get(),
    }
}

fn toggle(ui: &mut egui::Ui, on: &mut bool, label: RichText, tip: &str) {
    let b = Button::selectable(*on, label).min_size(Vec2::new(24.0, 24.0));
    if ui.add(b).on_hover_text(tip).clicked() {
        *on = !*on;
    }
}

fn divider(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(9.0, 22.0), Sense::hover());
    ui.painter().line_segment([r.center_top(), r.center_bottom()], Stroke::new(1.0, crate::theme::POPUP_EDGE));
}

/// What the property bar shows: the active tool's properties or those of
/// the selection.
pub struct BarInput<'a> {
    pub caps: Caps,
    pub props: Props,
    /// The selection: its author and subject (`None`: a tool's bar).
    pub author_subject: Option<(String, String)>,
    pub tool: Tool,
    /// The tool "make default" stores for.
    pub default_tool: Option<Tool>,
    /// Search results that can be marked for redaction.
    pub search_hits: usize,
    pub stamp_label: Option<&'a str>,
}

/// The property bar's contents (inside a frame of the caller's).
pub fn bar(ui: &mut egui::Ui, inp: &BarInput<'_>, act: &mut dyn FnMut(EditAction)) {
    let caps = inp.caps;
    let old = inp.props.clone();
    let mut p = inp.props.clone();
    ui.spacing_mut().item_spacing.x = 3.0;
    let mut shown = false;
    if caps.color || inp.tool == Tool::Typewriter {
        let mut c = Some(if inp.tool == Tool::Typewriter && inp.author_subject.is_none() { p.text.color } else { p.color });
        color_button(ui, &mut c, false, T::TipColor.get());
        if let Some(c) = c {
            if inp.tool == Tool::Typewriter && inp.author_subject.is_none() {
                p.text.color = c;
            } else {
                p.color = c;
            }
        }
        shown = true;
    }
    if caps.fill {
        let mut f = p.fill;
        color_button(ui, &mut f, true, if inp.tool == Tool::Redact { T::TipRedactFill.get() } else { T::TipFill.get() });
        p.fill = f;
        shown = true;
    }
    if caps.opacity {
        let mut pct = (p.opacity * 100.0).round();
        let r = ui.add(egui::DragValue::new(&mut pct).range(5.0..=100.0).speed(1.0).suffix(" %")).on_hover_text(T::TipOpacity.get());
        if r.changed() {
            p.opacity = (pct / 100.0).clamp(0.05, 1.0);
        }
        shown = true;
    }
    if caps.border {
        if shown {
            divider(ui);
        }
        let r = ui.add(egui::DragValue::new(&mut p.width).range(0.0..=24.0).speed(0.1).max_decimals(1).suffix(" pt")).on_hover_text(T::TipWidth.get());
        let _ = r;
        let (line_rect, r) = ui.allocate_exact_size(Vec2::new(30.0, 24.0), Sense::click());
        let lh = crate::motion::hover_t(ui, r.id.with("ls"), r.hovered());
        if lh > 0.01 {
            ui.painter().rect_filled(line_rect, CornerRadius::same(RADIUS), HOVER.gamma_multiply(lh));
        }
        let cy = line_rect.center().y;
        let ls = Stroke::new(1.6, *TEXT);
        if p.dashed {
            for x in [line_rect.left() + 6.0, line_rect.left() + 13.0, line_rect.left() + 20.0] {
                ui.painter().line_segment([egui::pos2(x, cy), egui::pos2(x + 4.0, cy)], ls);
            }
        } else {
            ui.painter().line_segment([egui::pos2(line_rect.left() + 6.0, cy), egui::pos2(line_rect.right() - 6.0, cy)], ls);
        }
        crate::a11y::label(&r, egui::accesskit::Role::Button, T::TipLineStyle.get());
        let r = r.on_hover_text(T::TipLineStyle.get());
        Popup::menu(&r).show(|ui| {
            ui.set_min_width(200.0);
            if ui.add(Button::selectable(!p.dashed, T::StyleSolid.get())).clicked() {
                p.dashed = false;
            }
            if ui.add(Button::selectable(p.dashed, T::StyleDashed.get())).clicked() {
                p.dashed = true;
            }
            ui.add_enabled_ui(p.dashed, |ui| {
                ui.horizontal(|ui| {
                    ui.label(T::DashLength.get());
                    ui.add(egui::DragValue::new(&mut p.dash).range(0.5..=30.0).speed(0.1).max_decimals(1).suffix(" pt"));
                });
            });
            if caps.cloud {
                ui.separator();
                let mut cloudy = p.cloud > 0.0;
                if ui.checkbox(&mut cloudy, T::Cloudy.get()).changed() {
                    p.cloud = if cloudy { 1.0 } else { 0.0 };
                }
                ui.add_enabled_ui(cloudy, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(T::CloudIntensity.get());
                        ui.add(egui::Slider::new(&mut p.cloud, 0.2..=2.0).max_decimals(1));
                    });
                });
            }
        });
        shown = true;
    }
    if caps.endings || caps.end_only {
        if shown {
            divider(ui);
        }
        if caps.endings {
            ending_button(ui, &mut p.endings[0], true, T::TipStartEnding.get());
        }
        ending_button(ui, &mut p.endings[1], false, T::TipEndEnding.get());
        shown = true;
    }
    if caps.text {
        if shown {
            divider(ui);
        }
        let t = &mut p.text;
        egui::ComboBox::from_id_salt("pdfrust-annot-font")
            .width(96.0)
            .selected_text(family_label(t.family))
            .show_ui(ui, |ui| {
                for f in [FontFamily::Helvetica, FontFamily::Times, FontFamily::Courier] {
                    ui.selectable_value(&mut t.family, f, family_label(f));
                }
            })
            .response
            .on_hover_text(T::TipFont.get());
        ui.add(egui::DragValue::new(&mut t.size).range(4.0..=144.0).speed(0.25).max_decimals(1).suffix(" pt")).on_hover_text(T::TipFontSize.get());
        toggle(ui, &mut t.bold, RichText::new("B").strong(), T::TipBold.get());
        toggle(ui, &mut t.italic, RichText::new("I").italics(), T::TipItalic.get());
        if inp.tool != Tool::Typewriter {
            let mut tc = Some(t.color);
            color_button(ui, &mut tc, false, T::TipTextColor.get());
            if let Some(c) = tc {
                t.color = c;
            }
        }
        for (a, tip) in [
            (pdfrust_annot::Align::Left, T::TipAlignLeft.get()),
            (pdfrust_annot::Align::Center, T::TipAlignCenter.get()),
            (pdfrust_annot::Align::Right, T::TipAlignRight.get()),
        ] {
            let (ar, resp) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::click());
            let on = t.align == a;
            let h = crate::motion::hover_t(ui, resp.id.with("al"), resp.hovered());
            if on {
                ui.painter().rect_filled(ar, CornerRadius::same(RADIUS), *crate::theme::ACCENT_SOFT);
            } else if h > 0.01 {
                ui.painter().rect_filled(ar, CornerRadius::same(RADIUS), HOVER.gamma_multiply(h));
            }
            let c = if on { *ACCENT } else { *TEXT };
            let st = Stroke::new(1.3, c);
            let x0 = ar.left() + 5.0;
            let x1 = ar.right() - 5.0;
            let mid = ar.center().x;
            for (dy, frac) in [(-4.0, 1.0_f32), (0.0, 0.65), (4.0, 0.85)] {
                let y = ar.center().y + dy;
                let w = (x1 - x0) * frac;
                let (lx0, lx1) = match a {
                    pdfrust_annot::Align::Left => (x0, x0 + w),
                    pdfrust_annot::Align::Center => (mid - w * 0.5, mid + w * 0.5),
                    pdfrust_annot::Align::Right => (x1 - w, x1),
                };
                ui.painter().line_segment([egui::pos2(lx0, y), egui::pos2(lx1, y)], st);
            }
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, tip));
            if resp.on_hover_text(tip).clicked() {
                t.align = a;
            }
        }
        shown = true;
    }
    // Tool-specific.
    if matches!(inp.tool, Tool::Distance | Tool::Perimeter | Tool::Area) && inp.author_subject.is_none() {
        if shown {
            divider(ui);
        }
        scale_button(ui, act);
        shown = true;
    }
    if inp.tool == Tool::Redact && inp.author_subject.is_none() {
        if shown {
            divider(ui);
        }
        ui.add_enabled_ui(inp.search_hits > 0, |ui| {
            if ui.button(T::MarkSearchResults.get()).on_hover_text(T::TipMarkSearchResults.get()).clicked() {
                act(EditAction::RedactSearch);
            }
        });
        shown = true;
    }
    if let Some(label) = inp.stamp_label {
        if shown {
            divider(ui);
        }
        ui.label(RichText::new(label).color(*TEXT_DIM));
        shown = true;
    }
    if inp.author_subject.is_none() && crate::annot_tools::input_of(inp.tool) == crate::annot_tools::Input::Poly {
        if shown {
            divider(ui);
        }
        ui.label(RichText::new(T::PolyHint.get()).size(crate::theme::CAPTION).color(*TEXT_DIM));
        shown = true;
    }
    for c in diff(&old, &p) {
        act(EditAction::Props(c));
    }
    // More: author, subject, defaults.
    if shown {
        divider(ui);
    }
    let r = crate::motion::icon_btn(ui, crate::icons::Icon::More, Vec2::new(26.0, 24.0), false, T::TipMoreProps.get());
    Popup::menu(&r).show(|ui| {
        ui.set_min_width(240.0);
        if let Some((author, subject)) = &inp.author_subject {
            let id = egui::Id::unique("pdfrust-annot-author");
            let mut a: String = ui.data_mut(|d| d.get_temp(id)).unwrap_or_else(|| author.clone());
            ui.label(RichText::new(T::Author.get()).color(*TEXT_DIM));
            let r = ui.add(egui::TextEdit::singleline(&mut a).desired_width(220.0));
            if r.changed() {
                ui.data_mut(|d| d.insert_temp(id, a.clone()));
            }
            if r.lost_focus() && a != *author {
                act(EditAction::Props(PropChange::Author(a.clone())));
                ui.data_mut(|d| d.remove::<String>(id));
            }
            let sid = egui::Id::unique("pdfrust-annot-subject");
            let mut s: String = ui.data_mut(|d| d.get_temp(sid)).unwrap_or_else(|| subject.clone());
            ui.label(RichText::new(T::Subject.get()).color(*TEXT_DIM));
            let r = ui.add(egui::TextEdit::singleline(&mut s).desired_width(220.0));
            if r.changed() {
                ui.data_mut(|d| d.insert_temp(sid, s.clone()));
            }
            if r.lost_focus() && s != *subject {
                act(EditAction::Props(PropChange::Subject(s.clone())));
                ui.data_mut(|d| d.remove::<String>(sid));
            }
            ui.separator();
        }
        ui.add_enabled_ui(inp.default_tool.is_some(), |ui| {
            if ui.button(T::MakeDefault.get()).on_hover_text(T::TipMakeDefault.get()).clicked() {
                act(EditAction::MakeDefault);
                ui.close();
            }
        });
        if inp.author_subject.is_none() {
            if ui.button(T::ResetDefault.get()).clicked() {
                act(EditAction::ResetDefault);
                ui.close();
            }
            // The author new annotations are signed with (a setting).
            ui.separator();
            ui.label(RichText::new(T::AuthorSetting.get()).color(*TEXT_DIM));
            let id = egui::Id::unique("pdfrust-annot-author-setting");
            let mut a: String = ui.data_mut(|d| d.get_temp(id)).unwrap_or_else(author_setting);
            let r = ui.add(egui::TextEdit::singleline(&mut a).hint_text(system_display_name()).desired_width(220.0));
            if r.changed() {
                ui.data_mut(|d| d.insert_temp(id, a.clone()));
            }
            if r.lost_focus() {
                if a.trim() != author_setting() {
                    act(EditAction::Author(a.trim().to_owned()));
                }
                ui.data_mut(|d| d.remove::<String>(id));
            }
        }
    });
}

/// The settings dialog's section of the annotation tools: the author name.
pub fn settings_section(ui: &mut egui::Ui) {
    ui.add_space(12.0);
    ui.add(egui::Label::new(RichText::new(T::SectionAnnotations.get().to_uppercase()).font(crate::theme::semibold(crate::theme::CAPTION)).color(*TEXT_DIM)).selectable(false));
    ui.add_space(3.0);
    let id = egui::Id::unique("pdfrust-settings-author");
    let current = author_setting();
    let mut a: String = ui.data_mut(|d| d.get_temp(id)).unwrap_or_else(|| current.clone());
    let system = system_display_name();
    egui::Grid::new("settings-annotations").num_columns(2).min_col_width(146.0).spacing([14.0, 9.0]).show(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(T::AuthorName.get()).color(*TEXT)).selectable(false));
        let r = ui.add(egui::TextEdit::singleline(&mut a).hint_text(system.as_str()).margin(egui::Margin::symmetric(8, 5)).desired_width(240.0));
        crate::a11y::label(&r, egui::accesskit::Role::TextInput, T::AuthorName.get());
        if r.changed() {
            ui.data_mut(|d| d.insert_temp(id, a.clone()));
        }
        if r.lost_focus() {
            if a.trim() != current {
                set_author(&a);
            }
            ui.data_mut(|d| d.remove::<String>(id));
        }
        ui.end_row();
    });
    ui.add(egui::Label::new(RichText::new(T::AuthorHint.fill(&[&system])).size(crate::theme::CAPTION).color(*TEXT_DIM)).selectable(false).wrap());
}

/// The measuring scale: "1 mm = 1 mm"; its popup sets it.
fn scale_button(ui: &mut egui::Ui, act: &mut dyn FnMut(EditAction)) {
    let (real, unit) = scale();
    let label = T::ScaleLabel.fill(&[&crate::l10n::num(real, if real.fract() == 0.0 { 0 } else { 2 }), &unit]);
    let r = ui.add(Button::new(RichText::new(label).size(crate::theme::LABEL))).on_hover_text(T::TipScale.get());
    Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_min_width(240.0);
        ui.label(RichText::new(T::ScaleTitle.get()).color(*TEXT));
        ui.add_space(4.0);
        let id = egui::Id::unique("pdfrust-annot-scale");
        let (mut r, mut u): (f64, String) = ui.data_mut(|d| d.get_temp(id)).unwrap_or((real, unit.clone()));
        ui.horizontal(|ui| {
            ui.label(T::ScalePaper.get());
            ui.add(egui::DragValue::new(&mut r).range(0.0001..=1_000_000.0).speed(0.1).max_decimals(4));
            egui::ComboBox::from_id_salt("pdfrust-annot-scale-unit").width(56.0).selected_text(u.as_str()).show_ui(ui, |ui| {
                for x in ["mm", "cm", "m", "km", "in", "ft", "yd", "mi"] {
                    ui.selectable_value(&mut u, x.to_string(), x);
                }
            });
        });
        ui.data_mut(|d| d.insert_temp(id, (r, u.clone())));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button(T::ScaleOneToOne.get()).clicked() {
                act(EditAction::Scale(1.0, "mm".into()));
                ui.data_mut(|d| d.remove::<(f64, String)>(id));
                ui.close();
            }
            let ok = Button::new(RichText::new(T::Apply.get()).font(crate::theme::semibold(crate::theme::LABEL)).color(*crate::theme::ON_ACCENT_FILL))
                .fill(*crate::theme::ACCENT_FILL)
                .stroke(Stroke::NONE);
            if ui.add(ok).clicked() {
                act(EditAction::Scale(r, u.clone()));
                ui.data_mut(|d| d.remove::<(f64, String)>(id));
                ui.close();
            }
        });
    });
}

/// The link dialog: where a new link goes.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkDialog {
    pub page: usize,
    pub rect: pdfrust_core::kurbo::Rect,
    pub to_page: bool,
    pub page_text: String,
    pub url: String,
    pub page_count: usize,
}

/// The answer of the link dialog: the target, or `None` (cancelled).
pub fn link_target(d: &LinkDialog) -> Option<pdfrust_annot::LinkTarget> {
    if d.to_page {
        let n: usize = d.page_text.trim().parse().ok()?;
        (n >= 1 && n <= d.page_count.max(1)).then_some(pdfrust_annot::LinkTarget::Page { page: n - 1, fit: pdfrust_annot::Fit::Page })
    } else {
        let u = d.url.trim();
        if u.is_empty() || u.chars().any(char::is_control) {
            return None;
        }
        // A bare address gets a scheme.
        let u = if crate::nav::scheme(u).is_some() { u.to_string() } else if u.contains('@') && !u.contains('/') { format!("mailto:{u}") } else { format!("https://{u}") };
        Some(pdfrust_annot::LinkTarget::Uri(u))
    }
}

pub fn link_dialog(ctx: &egui::Context, d: &mut LinkDialog, frame: egui::Frame, act: &mut dyn FnMut(EditAction)) {
    let width = crate::toolkit::dialog_width(ctx, 440.0);
    let r = egui::Modal::new(egui::Id::unique("pdfrust-link-dialog")).frame(frame).show(ctx, |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(RichText::new(T::LinkTitle.get()).size(crate::theme::SUBTITLE).color(*TEXT));
        ui.add_space(4.0);
        ui.radio_value(&mut d.to_page, true, T::LinkToPage.get());
        ui.add_enabled_ui(d.to_page, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(22.0);
                ui.add(egui::TextEdit::singleline(&mut d.page_text).desired_width(60.0));
                ui.label(RichText::new(T::LinkOfPages.fill(&[&d.page_count])).color(*TEXT_DIM));
            });
        });
        ui.radio_value(&mut d.to_page, false, T::LinkToUrl.get());
        ui.add_enabled_ui(!d.to_page, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(22.0);
                ui.add(egui::TextEdit::singleline(&mut d.url).hint_text("https://").desired_width(280.0));
            });
        });
        ui.add_space(10.0);
        let target = link_target(d);
        let mut answer = None;
        crate::toolkit::button_row(ui, |ui| {
            ui.add_enabled_ui(target.is_some(), |ui| {
                if crate::toolkit::primary(ui, T::LinkCreate.get()).clicked() {
                    answer = Some(target.clone());
                }
            });
            if ui.button(crate::edit::text::T::PromptCancel.get()).clicked() {
                answer = Some(None);
            }
        });
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        if enter && target.is_some() && answer.is_none() {
            answer = Some(target);
        }
        answer
    });
    let close = r.should_close();
    if let Some(a) = r.inner.or(close.then_some(None)) {
        act(EditAction::LinkAnswer(a));
    }
}

/// A selectable row with a glyph, for flyouts.
pub fn glyph_row(ui: &mut egui::Ui, selected: bool, label: &str, paint: impl FnOnce(&egui::Painter, egui::Rect, Color32)) -> egui::Response {
    let resp = ui.add(Button::selectable(selected, format!("        {label}")).min_size(Vec2::new(200.0, 26.0)));
    let icon = egui::Rect::from_center_size(egui::pos2(resp.rect.left() + 16.0, resp.rect.center().y), Vec2::splat(16.0));
    paint(ui.painter(), icon, if selected { *ACCENT } else { *TEXT });
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_round_trip_through_the_settings_file() {
        let mut p = builtin_props(Tool::Callout);
        p.color = [1.0, 0.0, 0.0];
        p.fill = None;
        p.opacity = 0.5;
        p.width = 2.5;
        p.dashed = true;
        p.dash = 4.0;
        p.endings = [LineEnding::Circle, LineEnding::ClosedArrow];
        p.text = TextStyle { family: FontFamily::Times, bold: true, italic: true, size: 14.0, color: [0.0, 0.0, 1.0], align: pdfrust_annot::Align::Center };
        let back = parse_props(&format_props(&p), builtin_props(Tool::Callout));
        assert_eq!(back, p);
        let s = AnnotSettings { author: "Ana Horvat".into(), scale_real: 0.1, scale_unit: "m".into(), defaults: vec![(Tool::Callout, p.clone()), (Tool::Ink, builtin_props(Tool::Ink))] };
        let back = AnnotSettings::parse(&s.format());
        assert_eq!((&back.author, back.scale_real, &back.scale_unit, &back.defaults[0]), (&s.author, s.scale_real, &s.scale_unit, &s.defaults[0]));
        // Colours are kept to 8 bits: the same file again.
        assert_eq!(back.format(), s.format());
        // Damage means defaults.
        let d = AnnotSettings::parse("garbage\nscale=x;m\ntool.nonsense=c=ff0000\ntool.ink=c=zz;w=999\n");
        assert_eq!(d.scale_real, 0.0);
        assert_eq!(d.defaults.len(), 1);
        assert_eq!(d.defaults[0].1.color, builtin_props(Tool::Ink).color);
        assert_eq!(d.defaults[0].1.width, 50.0, "clamped");
    }

    #[test]
    fn changes_become_edits_where_they_apply() {
        let old = builtin_props(Tool::Rect);
        let mut new = old.clone();
        new.width = 3.0;
        new.fill = Some([0.0, 1.0, 0.0]);
        let d = diff(&old, &new);
        assert_eq!(d.len(), 2);
        assert!(d.iter().any(|c| c.field() == 2) && d.iter().any(|c| c.field() == 4));
        let mut q = old.clone();
        for c in &d {
            c.apply(&mut q);
        }
        assert_eq!(q, new);
        assert!(diff(&old, &old).is_empty());
        assert!(caps_for_tool(Tool::Rect).fill && !caps_for_tool(Tool::Line).fill);
        assert!(caps_for_tool(Tool::Callout).end_only && !caps_for_tool(Tool::Callout).endings);
        assert!(caps_for_tool(Tool::Typewriter).text && !caps_for_tool(Tool::Typewriter).color);
        assert!(!caps_for_tool(Tool::None).any());
    }

    #[test]
    fn annotations_read_back_into_properties_and_edits() {
        let doc = pdfrust_scene::Document::from_bytes(std::sync::Arc::new(crate::edit::tests::one_page_pdf())).unwrap();
        let mut s = pdfrust_annot::EditSession::new(doc).unwrap();
        let mut spec = pdfrust_annot::ShapeSpec::rect(0, pdfrust_core::kurbo::Rect::new(10.0, 10.0, 60.0, 40.0), [1.0, 0.0, 0.0]);
        spec.border = Border::solid(2.0);
        let id = s.add_shape(&spec).unwrap();
        let a = s.annotation(0, id).unwrap();
        assert_eq!(tool_of_annotation(&a), Some(Tool::Rect));
        let p = Props::from_annotation(&a);
        assert_eq!((p.color, p.width, p.fill), ([1.0, 0.0, 0.0], 2.0, None));
        let e = edits_for_change(&a, &PropChange::Fill(Some([0.0, 0.0, 1.0])));
        assert_eq!(e, vec![AnnotEdit::Interior(Some([0.0, 0.0, 1.0]))]);
        assert!(edits_for_change(&a, &PropChange::Text(TextStyle::default())).is_empty(), "a square has no text");
        s.edit_annotation_many(0, id, &e).unwrap();
        assert_eq!(s.annotation(0, id).unwrap().interior, Some([0.0, 0.0, 1.0]));
        let e = edits_for_change(&a, &PropChange::Border { width: 4.0, dashed: true, dash: 2.0, cloud: 1.0 });
        assert!(matches!(&e[..], [AnnotEdit::Border(b)] if b.width == 4.0 && b.cloudy == Some(1.0) && b.style == BorderStyle::Dashed));
        // A redaction mark keeps its outline and fill in its style.
        let rid = s.add_redaction_rects(0, &[pdfrust_core::kurbo::Rect::new(10.0, 50.0, 80.0, 60.0)], &RedactStyle::default()).unwrap();
        let r = s.annotation(0, rid).unwrap();
        assert_eq!(tool_of_annotation(&r), Some(Tool::Redact));
        let e = edits_for_change(&r, &PropChange::Fill(None));
        assert!(matches!(&e[..], [AnnotEdit::Redact(st)] if st.interior.is_none()));
    }

    #[test]
    fn link_dialog_answers() {
        let mut d = LinkDialog { page: 0, rect: pdfrust_core::kurbo::Rect::ZERO, to_page: true, page_text: "3".into(), url: String::new(), page_count: 5 };
        assert!(matches!(link_target(&d), Some(pdfrust_annot::LinkTarget::Page { page: 2, .. })));
        d.page_text = "9".into();
        assert_eq!(link_target(&d), None);
        d.to_page = false;
        d.url = "example.com/a".into();
        assert_eq!(link_target(&d), Some(pdfrust_annot::LinkTarget::Uri("https://example.com/a".into())));
        d.url = "ana@example.com".into();
        assert_eq!(link_target(&d), Some(pdfrust_annot::LinkTarget::Uri("mailto:ana@example.com".into())));
        d.url = "  ".into();
        assert_eq!(link_target(&d), None);
    }
}
