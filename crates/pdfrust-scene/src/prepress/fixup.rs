//! Fixups: pure data transforms that produce new page content. Nothing is
//! written here: each fixup returns the replacement content stream bytes
//! and the resources it needs ([`FixupResult`]); the writer
//! (`pdfrust-edit`) replaces the page's `/Contents` with them (or appends
//! an overlay stream) and adds the resources.
//!
//! Fixups on content streams ([`fix_content`]):
//! * RGB to CMYK: `rg`/`RG`, and `sc`/`scn` in `DeviceRGB` or in resource
//!   colour spaces the [`FixupContext`] lists as RGB, become CMYK through a
//!   [`ColorConverter`] (the output intent's profile, else generic).
//! * Spot to process: colours in Separation spaces of the context become
//!   their alternate as CMYK (CMYK alternates as they are; Lab, RGB and gray
//!   alternates through the converter).
//! * Black text to overprint: 100 % black text shows get an ExtGState
//!   with `/op true /OPM 1` before them (and one turning it off after, when
//!   overprint was off).
//! * White overprint removed: white fills/strokes/text that overprint get an
//!   ExtGState turning overprint off before the path (and back on after).
//!
//! Printer's marks ([`marks_overlay`]): crop and bleed marks round the
//! TrimBox in the registration colour (`/Separation /All`), as an overlay
//! content stream in default user space, with the MediaBox the marks need.
//!
//! Not handled here (needs writer support or other objects): images,
//! shadings, colours inside form XObjects, patterns, Type 3 glyphs and
//! annotation appearances (their own streams: run [`fix_content`] on each
//! with that stream's resources); DeviceN spaces; ICC-based RGB images.

use std::collections::HashMap;
use std::fmt::Write as _;

use hayro_interpret::Function;
use hayro_interpret::hayro_syntax::object::{Dict, Name, Object, Stream};
use pdfrust_core::kurbo::Rect;

use super::boxes::{BoxKind, PageBoxes};
use super::cmyk::{ProofIntent, RgbToCmyk};
use super::color;
use super::proof::OutputProfile;
use super::sep::{AltSpace, SpotAlternate};
use crate::Document;

/// RGB to the output CMYK.
pub struct ColorConverter(RgbToCmyk);

impl ColorConverter {
    pub fn generic() -> Self {
        Self(RgbToCmyk::generic())
    }

    pub fn from_profile(p: &OutputProfile, intent: ProofIntent, black_point_compensation: bool) -> Self {
        Self(RgbToCmyk::from_profile_with(p.data(), intent, black_point_compensation, false).unwrap_or_else(RgbToCmyk::generic))
    }

    /// Through the document's output intent profile, else generic.
    pub fn for_document(d: &Document, intent: ProofIntent) -> Self {
        match d.output_intent_profile() {
            Some(p) => Self::from_profile(&p, intent, intent == ProofIntent::RelativeColorimetric),
            None => Self::generic(),
        }
    }

    pub fn is_icc(&self) -> bool {
        self.0.is_icc()
    }

    /// sRGB 0..1 to CMYK 0..1.
    pub fn rgb(&self, rgb: [f32; 3]) -> [f32; 4] {
        self.0.one(rgb)
    }

    /// A spot colour's alternate at tint `t` as CMYK.
    pub fn spot(&self, alt: &SpotAlternate, t: f32) -> [f32; 4] {
        let v = alt.at(t);
        match alt.space {
            AltSpace::Cmyk => v,
            AltSpace::Gray => [0.0, 0.0, 0.0, 1.0 - v[0]],
            AltSpace::Rgb => self.rgb([v[0], v[1], v[2]]),
            AltSpace::Lab => self.rgb(color::lab_to_srgb([v[0], v[1], v[2]])),
        }
    }
}

/// What a content stream's resources mean for the fixups.
#[derive(Debug, Clone, Default)]
pub struct FixupContext {
    /// Colour space resource names that are RGB (DeviceRGB, CalRGB, ICC
    /// with 3 components, not Lab).
    pub rgb_spaces: Vec<String>,
    /// Separation colour space resources: name to alternate.
    pub spots: HashMap<String, SpotAlternate>,
    /// ExtGState names that turn fill overprint on / off.
    pub op_on: Vec<String>,
    pub op_off: Vec<String>,
}

impl FixupContext {
    /// From a resource dictionary.
    pub fn from_resources(color_spaces: &Dict<'_>, ext_g_states: &Dict<'_>) -> Self {
        let mut c = Self::default();
        for k in color_spaces.keys() {
            let name = String::from_utf8_lossy(k.as_ref()).into_owned();
            match color_spaces.get::<Object<'_>>(k.as_ref()) {
                Some(Object::Name(n)) if n.as_str() == "DeviceRGB" => c.rgb_spaces.push(name),
                Some(Object::Array(a)) => {
                    let mut it = a.flex_iter();
                    match it.next::<Name<'_>>().as_ref().map(|n| n.as_str()) {
                        Some("CalRGB") => c.rgb_spaces.push(name),
                        Some("ICCBased") => {
                            let n = it.next::<Stream<'_>>().and_then(|s| {
                                let lab = s.decoded().ok().is_some_and(|d| d.get(16..20) == Some(b"Lab "));
                                (!lab).then(|| s.dict().get::<u8>(b"N")).flatten()
                            });
                            if n == Some(3) {
                                c.rgb_spaces.push(name);
                            }
                        }
                        Some("Separation") => {
                            let _colorant = it.next::<Name<'_>>();
                            let alt = it.next::<Object<'_>>();
                            let f = it.next::<Object<'_>>().and_then(|o| Function::new(&o));
                            if let (Some(alt), Some(f)) = (alt, f) {
                                if let Some(a) = sample_alternate(&alt, &f) {
                                    c.spots.insert(name, a);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        for k in ext_g_states.keys() {
            let name = String::from_utf8_lossy(k.as_ref()).into_owned();
            if let Some(gs) = ext_g_states.get::<Dict<'_>>(k.as_ref()) {
                match gs.get::<bool>(b"op").or_else(|| gs.get::<bool>(b"OP")) {
                    Some(true) => c.op_on.push(name),
                    Some(false) => c.op_off.push(name),
                    None => {}
                }
            }
        }
        c
    }
}

fn sample_alternate(alt: &Object<'_>, f: &Function) -> Option<SpotAlternate> {
    let space = match alt {
        Object::Name(n) => match n.as_str() {
            "DeviceCMYK" => AltSpace::Cmyk,
            "DeviceRGB" => AltSpace::Rgb,
            "DeviceGray" => AltSpace::Gray,
            _ => return None,
        },
        Object::Array(a) => {
            let mut it = a.flex_iter();
            match it.next::<Name<'_>>()?.as_str() {
                "Lab" => AltSpace::Lab,
                "CalRGB" => AltSpace::Rgb,
                "CalGray" => AltSpace::Gray,
                "ICCBased" => match it.next::<Stream<'_>>()?.dict().get::<u8>(b"N")? {
                    1 => AltSpace::Gray,
                    3 => AltSpace::Rgb,
                    4 => AltSpace::Cmyk,
                    _ => return None,
                },
                _ => return None,
            }
        }
        _ => return None,
    };
    let mut samples = Vec::new();
    for s in 0..=SpotAlternate::STEPS {
        let mut out = [0.0f32; 4];
        let n = f.num_outputs().min(4);
        f.eval(&[s as f32 / SpotAlternate::STEPS as f32], &mut out[..n])?;
        samples.push(out);
    }
    Some(SpotAlternate { space, samples })
}

/// Which fixups to apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fixups {
    pub rgb_to_cmyk: bool,
    pub spot_to_process: bool,
    pub black_text_overprint: bool,
    pub remove_white_overprint: bool,
}

/// A resource the new content uses: `category` (`ExtGState`,
/// `ColorSpace`) / `name` = `object` (PDF object syntax).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceAdd {
    pub category: &'static str,
    pub name: String,
    pub object: String,
}

/// The result of a fixup.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FixupResult {
    /// The new content stream (uncompressed).
    pub content: Vec<u8>,
    /// Resources to add to the stream's resource dictionary.
    pub resources: Vec<ResourceAdd>,
    /// Operators changed or inserted.
    pub changes: usize,
    /// For marks: the MediaBox (default user space) the marks need; the
    /// writer enlarges the page's MediaBox (and CropBox) to it.
    pub media_box: Option<Rect>,
}

pub const OP_ON: &str = "PdfrustOpOn";
pub const OP_OFF: &str = "PdfrustOpOff";
pub const REGISTRATION: &str = "PdfrustAll";

// ------------------------------------------------------------- tokenizer

#[derive(Debug, Clone, PartialEq)]
enum Tok<'a> {
    /// An operand (number, name, string, array, dictionary), raw.
    Operand(&'a [u8]),
    Operator(&'a [u8]),
    /// An inline image `BI ... ID ... EI`, raw.
    Inline(&'a [u8]),
}

fn is_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0)
}

fn is_delim(c: u8) -> bool {
    matches!(c, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

/// Split content into operands and operators, keeping their bytes.
fn tokenize(s: &[u8]) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let mut i = 0;
    let n = s.len();
    while i < n {
        let c = s[i];
        if is_ws(c) {
            i += 1;
            continue;
        }
        let start = i;
        match c {
            b'%' => {
                while i < n && s[i] != b'\n' && s[i] != b'\r' {
                    i += 1;
                }
                continue;
            }
            b'(' => {
                let mut depth = 0;
                while i < n {
                    match s[i] {
                        b'\\' => i += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                out.push(Tok::Operand(&s[start..i.min(n)]));
            }
            b'<' if s.get(i + 1) == Some(&b'<') => {
                i = skip_nested(s, i, b"<<", b">>");
                out.push(Tok::Operand(&s[start..i]));
            }
            b'<' => {
                while i < n && s[i] != b'>' {
                    i += 1;
                }
                i = (i + 1).min(n);
                out.push(Tok::Operand(&s[start..i]));
            }
            b'[' => {
                i = skip_nested(s, i, b"[", b"]");
                out.push(Tok::Operand(&s[start..i]));
            }
            b'/' => {
                i += 1;
                while i < n && !is_ws(s[i]) && !is_delim(s[i]) {
                    i += 1;
                }
                out.push(Tok::Operand(&s[start..i]));
            }
            _ => {
                while i < n && !is_ws(s[i]) && !is_delim(s[i]) {
                    i += 1;
                }
                if i == start {
                    // A stray delimiter.
                    i += 1;
                }
                let t = &s[start..i];
                let numeric = t.iter().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+'));
                if numeric || t == b"true" || t == b"false" || t == b"null" {
                    out.push(Tok::Operand(t));
                } else if t == b"BI" {
                    // Up to `EI` preceded by whitespace after `ID`.
                    let id = find(s, i, b"ID").map_or(n, |p| p + 2);
                    let mut j = id + 1;
                    let mut end = n;
                    while j + 2 <= n {
                        if &s[j..j + 2] == b"EI" && is_ws(s[j - 1]) && (j + 2 == n || is_ws(s[j + 2])) {
                            end = j + 2;
                            break;
                        }
                        j += 1;
                    }
                    i = end;
                    out.push(Tok::Inline(&s[start..end]));
                } else {
                    out.push(Tok::Operator(t));
                }
            }
        }
    }
    out
}

fn find(s: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    (from..s.len().saturating_sub(pat.len() - 1)).find(|&i| &s[i..i + pat.len()] == pat && (i == 0 || is_ws(s[i - 1])))
}

fn skip_nested(s: &[u8], mut i: usize, open: &[u8], close: &[u8]) -> usize {
    let mut depth = 0;
    while i < s.len() {
        if s[i..].starts_with(open) {
            depth += 1;
            i += open.len();
        } else if s[i..].starts_with(close) {
            depth -= 1;
            i += close.len();
            if depth == 0 {
                return i;
            }
        } else if s[i] == b'(' {
            // A string inside: skip it whole.
            let mut d = 0;
            while i < s.len() {
                match s[i] {
                    b'\\' => i += 1,
                    b'(' => d += 1,
                    b')' => {
                        d -= 1;
                        if d == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    s.len()
}

fn num(t: &[u8]) -> Option<f32> {
    std::str::from_utf8(t).ok()?.parse().ok()
}

fn fmt(v: f32) -> String {
    let v = (v.clamp(0.0, 1.0) * 10000.0).round() / 10000.0;
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() { "0".into() } else { s.to_owned() }
}

fn cmyk_ops(c: [f32; 4], stroke: bool) -> String {
    format!("{} {} {} {} {}", fmt(c[0]), fmt(c[1]), fmt(c[2]), fmt(c[3]), if stroke { "K" } else { "k" })
}

// ------------------------------------------------------------ the rewrite

#[derive(Debug, Clone, Copy, PartialEq)]
enum Space {
    Gray,
    Rgb,
    Cmyk,
    /// A context spot (index into the spot list).
    Spot(usize),
    Other,
}

#[derive(Debug, Clone)]
struct Paint {
    space: Space,
    comps: Vec<f32>,
}

impl Paint {
    fn initial() -> Self {
        Self { space: Space::Gray, comps: vec![0.0] }
    }

    fn white(&self) -> bool {
        match self.space {
            Space::Gray => self.comps.first().is_some_and(|v| *v >= 1.0),
            Space::Cmyk => self.comps.len() >= 4 && self.comps.iter().all(|v| *v <= 0.0),
            _ => false,
        }
    }

    fn pure_black(&self) -> bool {
        match self.space {
            Space::Gray => self.comps.first().is_some_and(|v| *v <= 0.0),
            Space::Cmyk => self.comps.len() >= 4 && self.comps[..3].iter().all(|v| *v <= 0.0) && self.comps[3] >= 1.0,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
struct State {
    fill: Paint,
    stroke: Paint,
    op: bool,
    stroke_op: bool,
}

/// Apply `fixes` to content stream `content` with its resources' `ctx`.
pub fn fix_content(content: &[u8], ctx: &FixupContext, fixes: Fixups, conv: &ColorConverter) -> FixupResult {
    let toks = tokenize(content);
    let spot_names: Vec<&String> = ctx.spots.keys().collect();
    let mut out: Vec<String> = Vec::new();
    let mut st = State { fill: Paint::initial(), stroke: Paint::initial(), op: false, stroke_op: false };
    let mut stack: Vec<State> = Vec::new();
    let mut operands: Vec<&[u8]> = Vec::new();
    let mut path_start: Option<usize> = None;
    let mut changes = 0;
    let mut used_on = false;
    let mut used_off = false;
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    for t in &toks {
        let op = match t {
            Tok::Operand(o) => {
                operands.push(o);
                continue;
            }
            Tok::Inline(raw) => {
                out.push(text(raw));
                continue;
            }
            Tok::Operator(op) => *op,
        };
        let nums: Vec<f32> = operands.iter().filter_map(|o| num(o)).collect();
        let raw_line = || {
            let mut s = operands.iter().map(|o| text(o)).collect::<Vec<_>>().join(" ");
            if !s.is_empty() {
                s.push(' ');
            }
            s.push_str(&text(op));
            s
        };
        let mut line = Some(raw_line());
        let space_of = |name: &[u8]| -> Space {
            let n = String::from_utf8_lossy(name.strip_prefix(b"/").unwrap_or(name)).into_owned();
            match n.as_str() {
                "DeviceGray" | "G" => Space::Gray,
                "DeviceRGB" | "RGB" => Space::Rgb,
                "DeviceCMYK" | "CMYK" => Space::Cmyk,
                _ if ctx.rgb_spaces.contains(&n) => Space::Rgb,
                _ => spot_names.iter().position(|s| **s == n).map_or(Space::Other, Space::Spot),
            }
        };
        match op {
            b"q" => stack.push(st.clone()),
            b"Q" => {
                if let Some(s) = stack.pop() {
                    st = s;
                }
            }
            b"g" | b"G" => {
                let p = Paint { space: Space::Gray, comps: nums.clone() };
                if op == b"g" { st.fill = p } else { st.stroke = p }
            }
            b"k" | b"K" => {
                let p = Paint { space: Space::Cmyk, comps: nums.clone() };
                if op == b"k" { st.fill = p } else { st.stroke = p }
            }
            b"rg" | b"RG" => {
                let stroke = op == b"RG";
                if fixes.rgb_to_cmyk && nums.len() == 3 {
                    let c = conv.rgb([nums[0], nums[1], nums[2]]);
                    line = Some(cmyk_ops(c, stroke));
                    changes += 1;
                    let p = Paint { space: Space::Cmyk, comps: c.to_vec() };
                    if stroke { st.stroke = p } else { st.fill = p }
                } else {
                    let p = Paint { space: Space::Rgb, comps: nums.clone() };
                    if stroke { st.stroke = p } else { st.fill = p }
                }
            }
            b"cs" | b"CS" => {
                let stroke = op == b"CS";
                let sp = operands.first().map_or(Space::Other, |n| space_of(n));
                let convert = (fixes.rgb_to_cmyk && sp == Space::Rgb) || (fixes.spot_to_process && matches!(sp, Space::Spot(_)));
                if convert {
                    line = Some(format!("/DeviceCMYK {}", if stroke { "CS" } else { "cs" }));
                    changes += 1;
                }
                let comps = match sp {
                    Space::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
                    Space::Rgb => vec![0.0; 3],
                    Space::Spot(_) => vec![1.0],
                    _ => vec![0.0],
                };
                let p = Paint { space: sp, comps };
                if stroke { st.stroke = p } else { st.fill = p }
            }
            b"sc" | b"scn" | b"SC" | b"SCN" => {
                let stroke = op.starts_with(b"S");
                let cur = if stroke { st.stroke.space } else { st.fill.space };
                let conv_c = match cur {
                    Space::Rgb if fixes.rgb_to_cmyk && nums.len() == 3 => Some(conv.rgb([nums[0], nums[1], nums[2]])),
                    Space::Spot(i) if fixes.spot_to_process && nums.len() == 1 => Some(conv.spot(&ctx.spots[spot_names[i]], nums[0])),
                    _ => None,
                };
                match conv_c {
                    Some(c) => {
                        line = Some(format!("{} {} {} {} {}", fmt(c[0]), fmt(c[1]), fmt(c[2]), fmt(c[3]), text(op)));
                        changes += 1;
                        let p = Paint { space: Space::Cmyk, comps: c.to_vec() };
                        if stroke { st.stroke = p } else { st.fill = p }
                    }
                    None => {
                        let p = Paint { space: cur, comps: nums.clone() };
                        if stroke { st.stroke = p } else { st.fill = p }
                    }
                }
            }
            b"gs" => {
                let n = operands.first().map(|o| String::from_utf8_lossy(o.strip_prefix(b"/").unwrap_or(o)).into_owned()).unwrap_or_default();
                if ctx.op_on.contains(&n) || n == OP_ON {
                    st.op = true;
                    st.stroke_op = true;
                } else if ctx.op_off.contains(&n) || n == OP_OFF {
                    st.op = false;
                    st.stroke_op = false;
                }
            }
            b"m" | b"re" => {
                if path_start.is_none() {
                    path_start = Some(out.len());
                }
            }
            b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"S" | b"s" | b"n" => {
                let fills = !matches!(op, b"S" | b"s" | b"n");
                let strokes = matches!(op, b"B" | b"B*" | b"b" | b"b*" | b"S" | b"s");
                let white_op = (fills && st.op && st.fill.white()) || (strokes && st.stroke_op && st.stroke.white());
                if fixes.remove_white_overprint && white_op && op != b"n" {
                    let at = path_start.unwrap_or(out.len());
                    out.insert(at, format!("/{OP_OFF} gs"));
                    out.push(raw_line());
                    out.push(format!("/{OP_ON} gs"));
                    used_on = true;
                    used_off = true;
                    changes += 2;
                    line = None;
                }
                path_start = None;
            }
            b"Tj" | b"TJ" | b"'" | b"\"" => {
                let black = st.fill.pure_black();
                if fixes.black_text_overprint && black && !st.op {
                    out.push(format!("/{OP_ON} gs"));
                    out.push(raw_line());
                    out.push(format!("/{OP_OFF} gs"));
                    used_on = true;
                    used_off = true;
                    changes += 2;
                    line = None;
                } else if fixes.remove_white_overprint && st.op && st.fill.white() {
                    out.push(format!("/{OP_OFF} gs"));
                    out.push(raw_line());
                    out.push(format!("/{OP_ON} gs"));
                    used_on = true;
                    used_off = true;
                    changes += 2;
                    line = None;
                }
            }
            _ => {}
        }
        if let Some(l) = line {
            out.push(l);
        }
        operands.clear();
    }
    let mut resources = Vec::new();
    if used_on {
        resources.push(ResourceAdd { category: "ExtGState", name: OP_ON.into(), object: "<< /Type /ExtGState /OP true /op true /OPM 1 >>".into() });
    }
    if used_off {
        resources.push(ResourceAdd { category: "ExtGState", name: OP_OFF.into(), object: "<< /Type /ExtGState /OP false /op false >>".into() });
    }
    let mut content = out.join("\n").into_bytes();
    content.push(b'\n');
    FixupResult { content, resources, changes, media_box: None }
}

/// Printer's marks round a page's TrimBox.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkOptions {
    /// Mark length, points.
    pub length: f64,
    /// Gap between the trim (or bleed) corner and a mark, points.
    pub offset: f64,
    /// Line width, points.
    pub line_width: f64,
    /// Crop marks at the TrimBox corners.
    pub crop: bool,
    /// Bleed marks at the BleedBox corners.
    pub bleed: bool,
}

impl Default for MarkOptions {
    fn default() -> Self {
        Self { length: 14.17, offset: 8.5, line_width: 0.25, crop: true, bleed: false }
    }
}

/// Crop (and bleed) marks for a page as an overlay content stream in its
/// default user space (wrapped in `q ... Q`), the registration colour
/// resource and the MediaBox they need (the media box enlarged to hold
/// them).
pub fn marks_overlay(boxes: &PageBoxes, o: &MarkOptions) -> FixupResult {
    let trim = boxes.get(BoxKind::Trim).pdf;
    let bleed = boxes.get(BoxKind::Bleed).pdf.intersect(boxes.get(BoxKind::Media).pdf);
    let mut s = String::new();
    let _ = writeln!(s, "q /{REGISTRATION} CS 1 SCN {} w 0 J [] 0 d", o.line_width);
    let mut extent = boxes.get(BoxKind::Media).pdf.union(trim);
    let mut marks = |s: &mut String, r: Rect, gap: f64| {
        // Marks along each edge's extension, outside the corner by `gap`
        // (not into the bleed).
        let g = gap.max(0.0);
        let l = o.length;
        let corners = [(r.x0, r.y0, -1.0, -1.0), (r.x1, r.y0, 1.0, -1.0), (r.x1, r.y1, 1.0, 1.0), (r.x0, r.y1, -1.0, 1.0)];
        for (x, y, dx, dy) in corners {
            // Horizontal mark at height y, vertical mark at x.
            let (hx0, hx1) = (x + dx * g, x + dx * (g + l));
            let (vy0, vy1) = (y + dy * g, y + dy * (g + l));
            let _ = writeln!(s, "{hx0:.3} {y:.3} m {hx1:.3} {y:.3} l S");
            let _ = writeln!(s, "{x:.3} {vy0:.3} m {x:.3} {vy1:.3} l S");
            extent = extent.union(Rect::new(hx0.min(hx1), vy0.min(vy1), hx0.max(hx1), vy0.max(vy1)));
        }
    };
    // Crop marks start beyond the bleed.
    let bleed_gap = [trim.x0 - bleed.x0, trim.y0 - bleed.y0, bleed.x1 - trim.x1, bleed.y1 - trim.y1].into_iter().fold(0.0f64, f64::max);
    let mut changes = 0;
    if o.crop {
        marks(&mut s, trim, bleed_gap + o.offset);
        changes += 8;
    }
    if o.bleed && bleed != trim {
        marks(&mut s, bleed, o.offset);
        changes += 8;
    }
    s.push_str("Q\n");
    let pad = o.line_width;
    let media = extent.inflate(pad, pad);
    FixupResult {
        content: s.into_bytes(),
        resources: vec![ResourceAdd {
            category: "ColorSpace",
            name: REGISTRATION.into(),
            object: "[/Separation /All /DeviceCMYK << /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [1 1 1 1] /N 1 >>]".into(),
        }],
        changes,
        media_box: (media != boxes.get(BoxKind::Media).pdf).then_some(media),
    }
}

impl Document {
    /// The fixup context of page `index`'s own resources.
    pub fn fixup_context(&self, index: usize) -> Option<FixupContext> {
        let pages = self.pdf.pages();
        let page = pages.get(index)?;
        let r = page.resources();
        Some(FixupContext::from_resources(&r.color_spaces, &r.ext_g_states))
    }

    /// `fixes` applied to page `index`'s content (all its content streams,
    /// concatenated): the replacement for its `/Contents`.
    pub fn fix_page_content(&self, index: usize, fixes: Fixups, conv: &ColorConverter) -> Option<FixupResult> {
        let pages = self.pdf.pages();
        let page = pages.get(index)?;
        let content = page.page_stream()?.to_vec();
        let ctx = self.fixup_context(index)?;
        Some(fix_content(&content, &ctx, fixes, conv))
    }

    /// [`marks_overlay`] for page `index`.
    pub fn page_marks(&self, index: usize, o: &MarkOptions) -> Option<FixupResult> {
        Some(marks_overlay(&self.page_boxes(index)?, o))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prepress::tests::{at, page_pdf, render_page};

    fn s(r: &FixupResult) -> String {
        String::from_utf8_lossy(&r.content).into_owned()
    }

    #[test]
    fn tokenizer_keeps_strings_arrays_and_inline_images() {
        let t = tokenize(b"BT (a (b) \\) Tj) Tj [(x) 10 (y)] TJ ET BI /W 1 /H 1 ID \x00EI\xff EI Q % c\n<</A 1>> BDC");
        assert!(t.contains(&Tok::Operand(b"(a (b) \\) Tj)")));
        assert!(t.contains(&Tok::Operand(b"[(x) 10 (y)]")));
        assert!(t.iter().any(|x| matches!(x, Tok::Inline(r) if r.ends_with(b"EI") && r.len() > 20)));
        assert!(t.contains(&Tok::Operator(b"Q")) && t.contains(&Tok::Operand(b"<</A 1>>")));
        assert!(!t.contains(&Tok::Operator(b"c")));
    }

    #[test]
    fn rgb_and_spots_to_cmyk() {
        let ctx = {
            let mut c = FixupContext { rgb_spaces: vec!["CS0".into()], ..Default::default() };
            let samples = (0..=16).map(|i| [0.0, i as f32 / 16.0, 0.0, 0.0]).collect();
            c.spots.insert("Sp".into(), SpotAlternate { space: AltSpace::Cmyk, samples });
            c
        };
        let conv = ColorConverter::generic();
        let fixes = Fixups { rgb_to_cmyk: true, spot_to_process: true, ..Default::default() };
        let r = fix_content(b"1 0 0 rg 0 0 1 RG /CS0 cs 0 1 0 sc /Sp CS 0.5 SCN 0.2 g 0 0 1 1 re f", &ctx, fixes, &conv);
        let t = s(&r);
        assert!(t.contains("0 1 1 0 k") && t.contains("1 1 0 0 K"), "{t}");
        assert!(t.contains("/DeviceCMYK cs") && t.contains("1 0 1 0 sc"), "{t}");
        assert!(t.contains("/DeviceCMYK CS") && t.contains("0 0.5 0 0 SCN"), "{t}");
        assert!(t.contains("0.2 g") && t.contains("0 0 1 1 re"));
        assert_eq!(r.changes, 6);
        assert!(r.resources.is_empty());
        // The result renders as process colour.
        let d = page_pdf("", std::str::from_utf8(&fix_content(b"1 0 0 rg 0 0 100 100 re f", &ctx, fixes, &conv).content).unwrap(), &[]);
        let v = at(&render_page(&d), 50.0, 50.0);
        assert!(v[1] > 0.99 && v[2] > 0.99 && !render_page(&d).notes.rgb_converted, "{v:?}");
    }

    #[test]
    fn black_text_overprints_and_white_overprint_goes() {
        let ctx = FixupContext { op_on: vec!["OP".into()], ..Default::default() };
        let conv = ColorConverter::generic();
        let fixes = Fixups { black_text_overprint: true, remove_white_overprint: true, ..Default::default() };
        let src = b"BT /F 9 Tf 0 0 0 1 k (a) Tj 1 0 0 0 k (b) Tj ET q /OP gs 0 0 0 0 k 0 0 m 10 0 l 10 10 l f Q";
        let r = fix_content(src, &ctx, fixes, &conv);
        let t = s(&r);
        let lines: Vec<&str> = t.lines().collect();
        let i = lines.iter().position(|l| *l == "(a) Tj").unwrap();
        assert_eq!((lines[i - 1], lines[i + 1]), ("/PdfrustOpOn gs", "/PdfrustOpOff gs"), "{t}");
        let j = lines.iter().position(|l| *l == "(b) Tj").unwrap();
        assert_ne!(lines[j - 1], "/PdfrustOpOn gs");
        // The off state goes before the path, not inside it.
        let m = lines.iter().position(|l| *l == "0 0 m").unwrap();
        assert_eq!(lines[m - 1], "/PdfrustOpOff gs", "{t}");
        let f = lines.iter().position(|l| *l == "f").unwrap();
        assert_eq!(lines[f + 1], "/PdfrustOpOn gs");
        assert_eq!(r.resources.len(), 2);
        assert_eq!(r.changes, 4);
    }

    #[test]
    fn context_from_resources_and_page_fixups() {
        let tint = "<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [0 1 1 0] /N 1 >>";
        let d = page_pdf(
            &format!("/ColorSpace << /R /DeviceRGB /S [/Separation /Red /DeviceCMYK {tint}] >> /ExtGState << /O << /op true >> /N << /op false >> >>"),
            "/S cs 1 scn 0 0 50 50 re f /R cs 0 0 1 scn 50 50 50 50 re f",
            &[],
        );
        let ctx = d.fixup_context(0).unwrap();
        assert_eq!(ctx.rgb_spaces, ["R"]);
        assert_eq!((ctx.op_on.as_slice(), ctx.op_off.as_slice()), (&["O".to_owned()][..], &["N".to_owned()][..]));
        let a = &ctx.spots["S"];
        assert_eq!(a.space, AltSpace::Cmyk);
        assert_eq!(a.at(1.0), [0.0, 1.0, 1.0, 0.0]);
        let r = d.fix_page_content(0, Fixups { rgb_to_cmyk: true, spot_to_process: true, ..Default::default() }, &ColorConverter::for_document(&d, ProofIntent::Perceptual)).unwrap();
        let t = s(&r);
        assert!(t.contains("0 1 1 0 scn") && t.contains("1 1 0 0 scn"), "{t}");
    }

    #[test]
    fn crop_marks_round_the_trim_box() {
        use pdfrust_core::kurbo::Size;
        let mk = |kind, r: Rect| super::super::boxes::PageBox { kind, pdf: r, rect: r, explicit: true };
        let trim = Rect::new(20.0, 20.0, 120.0, 220.0);
        let boxes = PageBoxes {
            boxes: [
                mk(BoxKind::Media, Rect::new(0.0, 0.0, 140.0, 240.0)),
                mk(BoxKind::Crop, Rect::new(0.0, 0.0, 140.0, 240.0)),
                mk(BoxKind::Bleed, trim.inflate(9.0, 9.0)),
                mk(BoxKind::Trim, trim),
                mk(BoxKind::Art, trim),
            ],
            user_unit: 1.0,
            rotate: 0,
            page: Size::new(140.0, 240.0),
        };
        let r = marks_overlay(&boxes, &MarkOptions::default());
        let t = s(&r);
        assert!(t.starts_with("q /PdfrustAll CS 1 SCN") && t.ends_with("Q\n"));
        assert_eq!(t.matches(" l S").count(), 8);
        // The lower left horizontal mark: y = 20, from 20 - 17.5 to 20 - 31.67.
        assert!(t.contains("2.500 20.000 m -11.670 20.000 l S"), "{t}");
        let mb = r.media_box.expect("larger media box");
        assert!(mb.x0 < -11.0 && mb.y1 > 251.0, "{mb:?}");
        assert_eq!(r.resources[0].category, "ColorSpace");
        // Rendered: the marks are on every plate (registration).
        let d = page_pdf("/ColorSpace << /PdfrustAll [/Separation /All /DeviceCMYK << /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [1 1 1 1] /N 1 >>] >>", "q /PdfrustAll CS 1 SCN 2 w 10 50 m 90 50 l S Q", &[]);
        let v = at(&render_page(&d), 50.0, 50.0);
        assert!(v.iter().take(4).all(|x| *x > 0.99), "{v:?}");
    }
}
