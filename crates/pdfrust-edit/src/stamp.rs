//! Stamping pages: watermarks (text, an image or a page of a PDF; over or
//! under the content, with opacity, rotation, scale, position, tiled),
//! backgrounds (a colour, an image or a page), headers and footers (left,
//! centre and right text with page number, page count, page label, date,
//! file name and Bates number tokens), page numbers and Bates numbering
//! (across several files).
//!
//! Every stamp is a Form XObject drawn by a content stream of its own,
//! `q /PDFRUST << /Kind /Watermark >> BDC ... /PdfrustStampN Do EMC Q`
//! (a private marked-content tag, no /PieceInfo); inside it the stamp is an
//! /Artifact, so that tagged documents stay valid. [`find_stamps`] and
//! [`remove_stamps`] find them again (updating a stamp is removing it and
//! adding the new one).
//!
//! Text goes through pdfrust-annot's font service (`pdfrust_annot::fonts`):
//! WinAnsi text uses the standard fonts (Helvetica, Times, Courier, not
//! embedded) with their AFM widths; other text a subset of a system
//! TrueType font in the same style, embedded as a Type0 / Identity-H font
//! with /W and /ToUnicode, so any script shows, can be searched and copied.
//! Only characters no system font has are written as "?"
//! ([`StampOutcome::missing_glyphs`]).

use std::path::{Path, PathBuf};

use hayro_syntax::content::UntypedIter;
use hayro_syntax::object::{Dict, ObjectIdentifier};
use rustc_hash::FxHashSet;

use pdfrust_annot::fonts::{self, FontStyle};
use pdfrust_annot::obj::{Dict as ADict, Obj as AObj};
use crate::boxes::{multiply, PageGeometry};
use crate::writer::extras::{num, page_contents, Body, Extras, Obj, WRAP_END, WRAP_Q};
use crate::writer::{CatalogFrom, OutPage};
use crate::{Doc, EditError, Options, Outcome, Progress};

// ------------------------------------------------------------------ fonts

/// A standard font family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontFamily {
    #[default]
    Helvetica,
    Times,
    Courier,
}

/// One of the twelve standard text fonts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StampFont {
    pub family: FontFamily,
    pub bold: bool,
    pub italic: bool,
}

impl StampFont {
    pub fn base_font(self) -> &'static str {
        use FontFamily::*;
        match (self.family, self.bold, self.italic) {
            (Helvetica, false, false) => "Helvetica",
            (Helvetica, true, false) => "Helvetica-Bold",
            (Helvetica, false, true) => "Helvetica-Oblique",
            (Helvetica, true, true) => "Helvetica-BoldOblique",
            (Times, false, false) => "Times-Roman",
            (Times, true, false) => "Times-Bold",
            (Times, false, true) => "Times-Italic",
            (Times, true, true) => "Times-BoldItalic",
            (Courier, false, false) => "Courier",
            (Courier, true, false) => "Courier-Bold",
            (Courier, false, true) => "Courier-Oblique",
            (Courier, true, true) => "Courier-BoldOblique",
        }
    }
}

impl StampFont {
    fn style(self) -> FontStyle {
        let family = match self.family {
            FontFamily::Helvetica => fonts::FontFamily::Helvetica,
            FontFamily::Times => fonts::FontFamily::Times,
            FontFamily::Courier => fonts::FontFamily::Courier,
        };
        FontStyle { family, bold: self.bold, italic: self.italic }
    }
}

/// The font for the characters of some texts (pdfrust-annot's font
/// service): the standard font for WinAnsi text, else an embedded subset of
/// a system TrueType font.
pub(crate) struct TextFont {
    #[allow(dead_code)]
    pub font: StampFont,
    inner: fonts::TextFont,
    /// Some character has no glyph in the font chosen ("?").
    pub missing: bool,
}

impl TextFont {
    pub(crate) fn new(font: StampFont, texts: &[&str]) -> Self {
        let inner = fonts::TextFont::for_texts(texts, font.style());
        let missing = texts.iter().any(|t| !inner.shows_all(t));
        TextFont { font, inner, missing }
    }

    /// The string operand's bytes for `s` (one or two per character).
    #[cfg(test)]
    pub(crate) fn encode(&self, s: &str) -> Vec<u8> {
        self.inner.encode(s).bytes
    }

    /// Width of `s` at `size`.
    pub(crate) fn width(&self, s: &str, size: f64) -> f64 {
        self.inner.measure(s) * size / 1000.0
    }

    /// Ascent and descent at `size`.
    pub(crate) fn metrics(&self, size: f64) -> (f64, f64) {
        let (a, d) = self.inner.metrics();
        (a * size / 1000.0, d * size / 1000.0)
    }

    /// `BT ... Tj ET` showing `s` with its baseline starting at (x, y).
    pub(crate) fn show(&self, out: &mut Vec<u8>, name: &str, size: f64, x: f64, y: f64, s: &str) {
        out.extend_from_slice(format!("BT /{name} ").as_bytes());
        num(out, size);
        out.extend_from_slice(b" Tf ");
        num(out, x);
        out.push(b' ');
        num(out, y);
        out.extend_from_slice(b" Td ");
        out.extend_from_slice(self.inner.encode(s).hex().as_bytes());
        out.extend_from_slice(b" Tj ET
");
    }

    /// The font dictionary (a new object; an embedded font's program,
    /// descriptor, CID font and /ToUnicode are new objects too).
    pub(crate) fn object(&self, extras: &mut Extras) -> usize {
        let dict = self.inner.font_object(&mut |o| (extras.add(body_of(o)) as u32, 0));
        extras.add(Body::Obj(from_annot(&dict)))
    }
}

/// A new object of pdfrust-annot's object model (whose references are
/// indices of the [`Extras`]).
fn body_of(o: AObj) -> Body {
    match o {
        AObj::Stream(d, data) if d.get("Filter").is_some() => Body::Stream(dict_of(&d), data),
        AObj::Stream(d, data) => Body::flate(dict_of(&d), &data),
        o => Body::Obj(from_annot(&o)),
    }
}

fn dict_of(d: &ADict) -> Vec<(Vec<u8>, Obj)> {
    d.0.iter().map(|(k, v)| (k.clone(), from_annot(v))).collect()
}

fn from_annot(o: &AObj) -> Obj {
    match o {
        // Font objects have no booleans (nor direct streams).
        AObj::Null | AObj::Bool(_) | AObj::Stream(..) => Obj::Null,
        AObj::Int(i) => Obj::Int(*i),
        AObj::Real(r) => Obj::Real(*r),
        AObj::Str(s) => Obj::Str(s.clone()),
        AObj::Name(n) => Obj::Name(n.clone()),
        AObj::Array(a) => Obj::Array(a.iter().map(from_annot).collect()),
        AObj::Dict(d) => Obj::Dict(dict_of(d)),
        AObj::Ref(n, _) => Obj::Ref(*n as usize),
    }
}

// ------------------------------------------------------------------ specs

/// How text of a stamp looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    pub font: StampFont,
    /// Points.
    pub size: f64,
    /// RGB, 0..1.
    pub color: [f32; 3],
}

impl Default for TextStyle {
    fn default() -> Self {
        Self { font: StampFont::default(), size: 10.0, color: [0.0, 0.0, 0.0] }
    }
}

/// Where on the page (as shown) a watermark goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    #[default]
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

/// Odd or even pages (1-based: page 1 is odd).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Parity {
    #[default]
    All,
    Odd,
    Even,
}

/// The pages a stamp goes on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageSelect {
    /// These pages (0-based; `None`: every page).
    pub pages: Option<Vec<usize>>,
    pub parity: Parity,
}

impl PageSelect {
    pub fn all() -> Self {
        Self::default()
    }

    fn pages(&self, count: usize) -> Vec<usize> {
        let base: Vec<usize> = match &self.pages {
            Some(p) => {
                let mut v: Vec<usize> = p.iter().copied().filter(|&p| p < count).collect();
                v.sort_unstable();
                v.dedup();
                v
            }
            None => (0..count).collect(),
        };
        base.into_iter()
            .filter(|p| match self.parity {
                Parity::All => true,
                Parity::Odd => p % 2 == 0,
                Parity::Even => p % 2 == 1,
            })
            .collect()
    }
}

/// What a watermark or background shows.
#[derive(Debug, Clone, PartialEq)]
pub enum StampSource {
    /// Text (lines separated by `\n`; tokens as in headers).
    Text { text: String, style: TextStyle },
    /// A PNG or JPEG image file.
    Image(PathBuf),
    /// A page (0-based) of a PDF file.
    Page { file: PathBuf, page: usize },
    /// A colour (RGB, 0..1): backgrounds.
    Color([f32; 3]),
}

/// A watermark.
#[derive(Debug, Clone, PartialEq)]
pub struct Watermark {
    pub source: StampSource,
    /// Over the content (else under it).
    pub over: bool,
    /// 0..1.
    pub opacity: f32,
    /// Degrees, counter-clockwise.
    pub rotation: f64,
    /// Text: times its size; an image or page: its width as a part of the
    /// page's width.
    pub scale: f64,
    pub anchor: Anchor,
    /// Distance from the page's edges for the anchors at the edges, points.
    pub margin: f64,
    /// Moved by this much (points; right and up), after the anchor.
    pub offset: (f64, f64),
    /// Repeated over the whole page, this far apart (points).
    pub tile: Option<(f64, f64)>,
    pub pages: PageSelect,
}

impl Watermark {
    /// Diagonal grey text across the middle of every page, over the content.
    pub fn text(text: &str) -> Self {
        Self {
            source: StampSource::Text { text: text.into(), style: TextStyle { size: 60.0, color: [0.5, 0.5, 0.5], ..TextStyle::default() } },
            over: true,
            opacity: 0.3,
            rotation: 45.0,
            scale: 1.0,
            anchor: Anchor::Center,
            margin: 36.0,
            offset: (0.0, 0.0),
            tile: None,
            pages: PageSelect::all(),
        }
    }
}

/// Bates numbers: prefix, number with at least `digits` digits, suffix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bates {
    pub prefix: String,
    pub suffix: String,
    pub digits: usize,
    /// The first number.
    pub start: u64,
}

/// A date and time for the date token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StampDate {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
}

impl StampDate {
    /// Now (UTC; the caller gives local time where it matters).
    pub fn now_utc() -> Self {
        let (year, month, day, hour, minute, second) = crate::now_parts();
        Self { year, month, day, hour, minute, second }
    }

    /// `%Y %y %m %d %H %M %S %%` replaced.
    pub fn format(&self, f: &str) -> String {
        let mut out = String::new();
        let mut it = f.chars();
        while let Some(c) = it.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match it.next() {
                Some('Y') => out.push_str(&format!("{:04}", self.year)),
                Some('y') => out.push_str(&format!("{:02}", self.year.rem_euclid(100))),
                Some('m') => out.push_str(&format!("{:02}", self.month)),
                Some('d') => out.push_str(&format!("{:02}", self.day)),
                Some('H') => out.push_str(&format!("{:02}", self.hour)),
                Some('M') => out.push_str(&format!("{:02}", self.minute)),
                Some('S') => out.push_str(&format!("{:02}", self.second)),
                Some('%') => out.push('%'),
                Some(o) => {
                    out.push('%');
                    out.push(o);
                }
                None => out.push('%'),
            }
        }
        out
    }
}

/// Headers and footers: text in three slots (left, centre, right) at the
/// top and at the bottom of the page as shown. Tokens: `{page}`, `{pages}`,
/// `{label}`, `{date}` (in `date_format`), `{date:FORMAT}`, `{file}`,
/// `{bates}`.
#[derive(Debug, Clone, PartialEq)]
pub struct HeaderFooter {
    pub header: [Option<String>; 3],
    pub footer: [Option<String>; 3],
    pub style: TextStyle,
    /// Top, right, bottom, left: from the page's edges to the text, points.
    pub margins: (f64, f64, f64, f64),
    pub pages: PageSelect,
    /// `{page}` of the first page stamped (the others follow on, counting
    /// every page of the document).
    pub start: u64,
    pub date: Option<StampDate>,
    pub date_format: String,
    /// `{file}`: this, else the document's file name.
    pub file_name: Option<String>,
    pub bates: Option<Bates>,
}

impl Default for HeaderFooter {
    fn default() -> Self {
        Self {
            header: [None, None, None],
            footer: [None, None, None],
            style: TextStyle::default(),
            margins: (24.0, 36.0, 24.0, 36.0),
            pages: PageSelect::all(),
            start: 1,
            date: None,
            date_format: "%d.%m.%Y".into(),
            file_name: None,
            bates: None,
        }
    }
}

impl HeaderFooter {
    /// Page numbers ("{page} / {pages}" or another template) in the footer's
    /// `slot` (0 left, 1 centre, 2 right).
    pub fn page_numbers(template: &str, slot: usize) -> Self {
        let mut h = Self::default();
        h.footer[slot.min(2)] = Some(template.into());
        h
    }
}

/// The kinds of stamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StampKind {
    Watermark,
    Background,
    HeaderFooter,
    Bates,
}

impl StampKind {
    fn name(self) -> &'static str {
        match self {
            StampKind::Watermark => "Watermark",
            StampKind::Background => "Background",
            StampKind::HeaderFooter => "HeaderFooter",
            StampKind::Bates => "Bates",
        }
    }

    fn of(name: &[u8]) -> Option<Self> {
        [StampKind::Watermark, StampKind::Background, StampKind::HeaderFooter, StampKind::Bates].into_iter().find(|k| k.name().as_bytes() == name)
    }

    fn artifact(self) -> &'static str {
        match self {
            StampKind::Watermark => "/Type /Pagination /Subtype /Watermark",
            StampKind::Background => "/Type /Background",
            StampKind::HeaderFooter | StampKind::Bates => "/Type /Pagination",
        }
    }
}

/// What a stamping tool wrote.
#[derive(Debug, Clone)]
pub struct StampOutcome {
    pub outcome: Outcome,
    /// Pages stamped.
    pub stamped: usize,
    /// Some text had characters no font at hand has ("?").
    pub missing_glyphs: bool,
    /// The Bates number after the last one written.
    pub next_bates: Option<u64>,
}

// ------------------------------------------------------------- stamping

/// A stamp's Form XObject: content in shown space (points, y up).
struct FormSpec {
    content: Vec<u8>,
    resources: Vec<(Vec<u8>, Obj)>,
}

/// A stamp's Form XObject, in optional content group `oc` (a new object of
/// `extras`) when given: shown only while that layer is on.
fn form_object_in(extras: &mut Extras, kind: StampKind, size: (f64, f64), spec: FormSpec, oc: Option<usize>) -> usize {
    let mut data = format!("/Artifact << {} >> BDC\n", kind.artifact()).into_bytes();
    data.extend_from_slice(&spec.content);
    data.extend_from_slice(b"EMC\n");
    let mut dict = vec![
        (b"Type".to_vec(), Obj::name("XObject")),
        (b"Subtype".to_vec(), Obj::name("Form")),
        (b"BBox".to_vec(), Obj::nums(&[0.0, 0.0, size.0, size.1])),
        (b"Resources".to_vec(), Obj::Dict(spec.resources)),
        (b"PDFRUST".to_vec(), Obj::name(kind.name())),
    ];
    if let Some(oc) = oc {
        dict.push((b"OC".to_vec(), Obj::Ref(oc)));
    }
    extras.add(Body::flate(dict, &data))
}

/// More settings of the stamping tools (the `_ex` functions).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StampOptions {
    /// Headers and footers: `{pages}` shows this number instead of the one
    /// counted from the document (a preview made from some pages of it).
    pub total_pages: Option<u64>,
    /// The stamp is put in a new layer (optional content group) of this
    /// name, on by default, that viewers can hide and show; `None`: always
    /// shown. The document's own layers are kept.
    pub layer: Option<String>,
}

/// A PDF text string: ASCII as it is, otherwise UTF-16BE with its mark.
fn text_string(s: &str) -> Vec<u8> {
    if s.is_ascii() {
        return s.as_bytes().to_vec();
    }
    let mut b = vec![0xFE, 0xFF];
    for u in s.encode_utf16() {
        b.extend_from_slice(&u.to_be_bytes());
    }
    b
}

/// The layer `more` asks for, as a new object of `extras` (listed in the
/// new catalog's `/OCProperties`, on).
fn layer_of(extras: &mut Extras, more: &StampOptions) -> Option<usize> {
    let name = more.layer.as_ref()?;
    let k = extras.add(Body::Obj(Obj::Dict(vec![(b"Type".to_vec(), Obj::name("OCG")), (b"Name".to_vec(), Obj::Str(text_string(name)))])));
    extras.layers.push(k);
    Some(k)
}

/// The names of a page's XObjects (its own or inherited resources).
fn xobject_names(doc: &Doc, page: usize) -> FxHashSet<Vec<u8>> {
    let pages = doc.pdf().pages();
    let Some(p) = pages.get(page) else { return FxHashSet::default() };
    let xref = doc.pdf().xref();
    let mut cur = Some(p.raw().clone());
    for _ in 0..32 {
        let Some(d) = cur else { break };
        if let Some(res) = d.get::<Dict<'_>>(b"Resources") {
            return res.get::<Dict<'_>>(b"XObject").map(|x| x.keys().map(|k| k.to_vec()).collect()).unwrap_or_default();
        }
        cur = d.get_ref(b"Parent").and_then(|r| xref.get::<Dict<'_>>(r.into()));
    }
    FxHashSet::default()
}

/// Put form `form` on output page `i` (input page `page` of `doc`).
fn place(extras: &mut Extras, doc: &Doc, page: usize, i: usize, g: &PageGeometry, kind: StampKind, over: bool, form: usize) {
    let taken = xobject_names(doc, page);
    let used: FxHashSet<Vec<u8>> = extras.page(i).resources.iter().map(|r| r.1.clone()).collect();
    let name = (0..).map(|n| format!("PdfrustStamp{n}")).find(|n| !taken.contains(n.as_bytes()) && !used.contains(n.as_bytes())).unwrap();
    let mut s = format!("q /PDFRUST << /Kind /{} >> BDC ", kind.name()).into_bytes();
    for v in g.from_shown_up() {
        num(&mut s, v);
        s.push(b' ');
    }
    s.extend_from_slice(format!("cm /{name} Do EMC Q\n").as_bytes());
    let k = extras.add(Body::Stream(Vec::new(), s));
    let e = extras.page(i);
    if over {
        e.over.push(Obj::Ref(k));
    } else {
        e.under.insert(0, Obj::Ref(k));
    }
    e.resources.push((b"XObject".to_vec(), name.into_bytes(), Obj::Ref(form)));
}

fn gs(opacity: f32) -> Obj {
    let o = f64::from(opacity.clamp(0.0, 1.0));
    Obj::Dict(vec![(b"Type".to_vec(), Obj::name("ExtGState")), (b"ca".to_vec(), Obj::Real(o)), (b"CA".to_vec(), Obj::Real(o))])
}

fn color(out: &mut Vec<u8>, c: [f32; 3], op: &str) {
    for v in c {
        num(out, f64::from(v));
        out.push(b' ');
    }
    out.extend_from_slice(op.as_bytes());
    out.push(b'\n');
}

fn cm(out: &mut Vec<u8>, m: &[f64; 6]) {
    for v in m {
        num(out, *v);
        out.push(b' ');
    }
    out.extend_from_slice(b"cm\n");
}

/// What a watermark draws, centred on (0, 0): its content, size and
/// resources.
struct Item {
    draw: Vec<u8>,
    size: (f64, f64),
    resources: Vec<(Vec<u8>, Vec<u8>, Obj)>,
}

fn open_extra(file: &Path, opts: &Options) -> Result<Doc, EditError> {
    Doc::open_with(file, opts.password())
}

/// Tokens of a stamp text replaced.
struct Tokens<'t> {
    page: u64,
    pages: u64,
    label: &'t str,
    date: StampDate,
    date_format: &'t str,
    file: &'t str,
    bates: String,
}

fn expand(t: &str, k: &Tokens<'_>) -> String {
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('}') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let token = &rest[i + 1..i + j];
        match token {
            "page" => out.push_str(&k.page.to_string()),
            "pages" => out.push_str(&k.pages.to_string()),
            "label" => out.push_str(k.label),
            "date" => out.push_str(&k.date.format(k.date_format)),
            "file" => out.push_str(k.file),
            "bates" => out.push_str(&k.bates),
            t if t.starts_with("date:") => out.push_str(&k.date.format(&t[5..])),
            _ => out.push_str(&rest[i..=i + j]),
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out
}

fn bates_text(b: &Bates, n: u64) -> String {
    format!("{}{:0width$}{}", b.prefix, n, b.suffix, width = b.digits)
}

/// Text lines centred on (0, 0).
fn text_item(font: &TextFont, text: &str, style: &TextStyle, size: f64) -> Item {
    let lines: Vec<&str> = text.split('\n').collect();
    let lh = size * 1.2;
    let (asc, desc) = font.metrics(size);
    let w = lines.iter().map(|l| font.width(l, size)).fold(0.0, f64::max);
    let n = lines.len() as f64;
    let mut draw = Vec::new();
    color(&mut draw, style.color, "rg");
    for (j, l) in lines.iter().enumerate() {
        let y = ((n - 1.0) / 2.0 - j as f64) * lh - (asc - desc) / 2.0;
        font.show(&mut draw, "F0", size, -font.width(l, size) / 2.0, y, l);
    }
    Item { draw, size: (w, (n - 1.0) * lh + asc + desc), resources: Vec::new() }
}

/// The watermark drawn on a page of `size` (shown).
fn watermark_content(wm: &Watermark, item: &Item, size: (f64, f64)) -> Vec<u8> {
    let (w, h) = size;
    let (ow, oh) = item.size;
    let (s, c) = wm.rotation.to_radians().sin_cos();
    let (bw, bh) = ((ow * c).abs() + (oh * s).abs(), (ow * s).abs() + (oh * c).abs());
    let mut centers = Vec::new();
    match wm.tile {
        Some((gx, gy)) => {
            let (sx, sy) = ((bw + gx).max(1.0), (bh + gy).max(1.0));
            let mut y = sy / 2.0 + wm.offset.1.rem_euclid(sy) - sy;
            while y < h + sy {
                let mut x = sx / 2.0 + wm.offset.0.rem_euclid(sx) - sx;
                while x < w + sx {
                    centers.push((x, y));
                    x += sx;
                }
                y += sy;
                if centers.len() > 10_000 {
                    break;
                }
            }
        }
        None => {
            let m = wm.margin;
            let x = match wm.anchor {
                Anchor::TopLeft | Anchor::Left | Anchor::BottomLeft => m + bw / 2.0,
                Anchor::Top | Anchor::Center | Anchor::Bottom => w / 2.0,
                _ => w - m - bw / 2.0,
            };
            let y = match wm.anchor {
                Anchor::TopLeft | Anchor::Top | Anchor::TopRight => h - m - bh / 2.0,
                Anchor::Left | Anchor::Center | Anchor::Right => h / 2.0,
                _ => m + bh / 2.0,
            };
            centers.push((x + wm.offset.0, y + wm.offset.1));
        }
    }
    let mut out = b"q /G0 gs\n".to_vec();
    for (x, y) in centers {
        out.extend_from_slice(b"q ");
        cm(&mut out, &[c, s, -s, c, x, y]);
        out.extend_from_slice(&item.draw);
        out.extend_from_slice(b"Q\n");
    }
    out.extend_from_slice(b"Q\n");
    out
}

/// An image or page item of width `width` centred on (0, 0).
fn picture_item(extras: &mut Extras, source: &StampSource, extra: Option<&Doc>, width: f64, fill: Option<(f64, f64)>) -> Result<Option<Item>, String> {
    let (k, pw, ph, pre) = match source {
        StampSource::Image(path) => {
            let data = std::fs::read(path).map_err(|e| e.to_string())?;
            let (k, info) = crate::create::image_xobject(extras, &data)?;
            (k, f64::from(info.width), f64::from(info.height), None)
        }
        StampSource::Page { page, .. } => {
            let d = extra.ok_or("no document")?;
            let g = PageGeometry::of(d, *page).ok_or("no such page")?;
            let k = crate::boxes::page_form(extras, d, 1, *page).ok_or("no such page")?;
            let (pw, ph) = g.size();
            (k, pw, ph, Some(g.to_shown_up()))
        }
        _ => return Ok(None),
    };
    // Its size: `width` wide, or covering `fill` (backgrounds: fit).
    let s = match fill {
        Some((fw, fh)) => (fw / pw).min(fh / ph),
        None => width / pw,
    };
    let (ow, oh) = (pw * s, ph * s);
    let mut draw = b"q ".to_vec();
    match pre {
        // A page: its shown space, scaled.
        Some(m) => cm(&mut draw, &multiply(&m, &[s, 0.0, 0.0, s, -ow / 2.0, -oh / 2.0])),
        // An image: the unit square.
        None => cm(&mut draw, &[ow, 0.0, 0.0, oh, -ow / 2.0, -oh / 2.0]),
    }
    draw.extend_from_slice(b"/I0 Do Q\n");
    Ok(Some(Item { draw, size: (ow, oh), resources: vec![(b"XObject".to_vec(), b"I0".to_vec(), Obj::Ref(k))] }))
}

fn resources_of(items: &[(Vec<u8>, Vec<u8>, Obj)]) -> Vec<(Vec<u8>, Obj)> {
    let mut cats: Vec<(Vec<u8>, Obj)> = Vec::new();
    for (cat, name, v) in items {
        match cats.iter_mut().find(|c| &c.0 == cat) {
            Some((_, Obj::Dict(d))) => d.push((name.clone(), v.clone())),
            _ => cats.push((cat.clone(), Obj::Dict(vec![(name.clone(), v.clone())]))),
        }
    }
    cats
}

fn plan_of(doc: &Doc) -> Vec<OutPage> {
    (0..doc.page_count()).map(|page| OutPage { doc: 0, page, rotate: None }).collect()
}

fn image_error(path: &Path, reason: String) -> EditError {
    EditError::Open { path: path.to_path_buf(), reason }
}

fn source_doc(source: &StampSource, opts: &Options) -> Result<Option<Doc>, EditError> {
    match source {
        StampSource::Page { file, page } => {
            let d = open_extra(file, opts)?;
            if *page >= d.page_count() {
                return Err(EditError::PageOutOfRange { page: *page, count: d.page_count() });
            }
            Ok(Some(d))
        }
        _ => Ok(None),
    }
}

fn source_path(source: &StampSource) -> PathBuf {
    match source {
        StampSource::Image(p) | StampSource::Page { file: p, .. } => p.clone(),
        _ => PathBuf::new(),
    }
}

/// `doc` with watermark `wm`.
pub fn add_watermark(doc: Doc, wm: &Watermark, out: &Path, opts: &Options, progress: &Progress) -> Result<StampOutcome, EditError> {
    crate::legacy(add_watermark_out(doc, wm, out, opts, &crate::Output::default(), progress), out)
}

/// [`add_watermark`] writing the file as `output` says.
pub fn add_watermark_out(
    doc: Doc,
    wm: &Watermark,
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<StampOutcome, crate::ProcessError> {
    add_watermark_ex(doc, wm, &StampOptions::default(), out, opts, output, progress)
}

/// [`add_watermark_out`] with more settings ([`StampOptions::layer`]: the
/// watermark as a layer that can be hidden).
pub fn add_watermark_ex(
    doc: Doc,
    wm: &Watermark,
    more: &StampOptions,
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<StampOutcome, crate::ProcessError> {
    let extra = source_doc(&wm.source, opts)?;
    let mut extras = Extras::default();
    let oc = layer_of(&mut extras, more);
    let pages = wm.pages.pages(doc.page_count());
    let mut missing = false;
    // One form per page size (the watermark is the same on all of them).
    let mut forms: Vec<((i64, i64), usize)> = Vec::new();
    let text_font = match &wm.source {
        StampSource::Text { text, style } => {
            let f = TextFont::new(style.font, &[text]);
            missing = f.missing;
            Some((f.object(&mut extras), f))
        }
        _ => None,
    };
    for &p in &pages {
        let Some(g) = PageGeometry::of(&doc, p) else { continue };
        let size = g.size();
        let key = ((size.0 * 100.0).round() as i64, (size.1 * 100.0).round() as i64);
        let form = match forms.iter().find(|f| f.0 == key) {
            Some(f) => f.1,
            None => {
                let item = match (&wm.source, &text_font) {
                    (StampSource::Text { text, style }, Some((fk, f))) => {
                        let mut it = text_item(f, text, style, style.size * wm.scale);
                        it.resources.push((b"Font".to_vec(), b"F0".to_vec(), Obj::Ref(*fk)));
                        it
                    }
                    (StampSource::Color(c), _) => {
                        let mut draw = Vec::new();
                        color(&mut draw, *c, "rg");
                        draw.extend_from_slice(format!("{} {} {} {} re f\n", -size.0 / 2.0, -size.1 / 2.0, size.0, size.1).as_bytes());
                        Item { draw, size, resources: Vec::new() }
                    }
                    (s, _) => picture_item(&mut extras, s, extra.as_ref(), wm.scale * size.0, None)
                        .map_err(|e| image_error(&source_path(s), e))?
                        .expect("a picture"),
                };
                let content = watermark_content(wm, &item, size);
                let mut res = item.resources.clone();
                res.push((b"ExtGState".to_vec(), b"G0".to_vec(), gs(wm.opacity)));
                let k = form_object_in(&mut extras, StampKind::Watermark, size, FormSpec { content, resources: resources_of(&res) }, oc);
                forms.push((key, k));
                k
            }
        };
        place(&mut extras, &doc, p, p, &g, StampKind::Watermark, wm.over, form);
    }
    finish(doc, extra, extras, pages.len(), missing, None, out, opts, output, progress)
}

#[allow(clippy::too_many_arguments)]
fn finish(
    doc: Doc,
    extra: Option<Doc>,
    extras: Extras,
    stamped: usize,
    missing: bool,
    next_bates: Option<u64>,
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<StampOutcome, crate::ProcessError> {
    let plan = plan_of(&doc);
    let mut docs = vec![doc];
    docs.extend(extra);
    let outcome = crate::organize::run_x_out(docs, plan, CatalogFrom::Full(0), extras, out, opts, output, progress)?;
    Ok(StampOutcome { outcome, stamped, missing_glyphs: missing, next_bates })
}

/// A background: a colour, image or page under the content of the pages,
/// filling them (an image or page fitted, keeping its proportions).
pub fn add_background(
    doc: Doc,
    fill: &StampSource,
    opacity: f32,
    pages: &PageSelect,
    out: &Path,
    opts: &Options,
    progress: &Progress,
) -> Result<StampOutcome, EditError> {
    crate::legacy(add_background_out(doc, fill, opacity, pages, out, opts, &crate::Output::default(), progress), out)
}

/// [`add_background`] writing the file as `output` says.
#[allow(clippy::too_many_arguments)]
pub fn add_background_out(
    doc: Doc,
    fill: &StampSource,
    opacity: f32,
    pages: &PageSelect,
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<StampOutcome, crate::ProcessError> {
    add_background_ex(doc, fill, opacity, pages, &StampOptions::default(), out, opts, output, progress)
}

/// [`add_background_out`] with more settings ([`StampOptions::layer`]).
#[allow(clippy::too_many_arguments)]
pub fn add_background_ex(
    doc: Doc,
    fill: &StampSource,
    opacity: f32,
    pages: &PageSelect,
    more: &StampOptions,
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<StampOutcome, crate::ProcessError> {
    let extra = source_doc(fill, opts)?;
    let mut extras = Extras::default();
    let oc = layer_of(&mut extras, more);
    let list = pages.pages(doc.page_count());
    let mut forms: Vec<((i64, i64), usize)> = Vec::new();
    for &p in &list {
        let Some(g) = PageGeometry::of(&doc, p) else { continue };
        let size = g.size();
        let key = ((size.0 * 100.0).round() as i64, (size.1 * 100.0).round() as i64);
        let form = match forms.iter().find(|f| f.0 == key) {
            Some(f) => f.1,
            None => {
                let mut content = b"q /G0 gs\n".to_vec();
                let mut res = vec![(b"ExtGState".to_vec(), b"G0".to_vec(), gs(opacity))];
                match fill {
                    StampSource::Color(c) => {
                        color(&mut content, *c, "rg");
                        content.extend_from_slice(format!("0 0 {} {} re f\n", size.0, size.1).as_bytes());
                    }
                    StampSource::Text { .. } => {}
                    s => {
                        let item = picture_item(&mut extras, s, extra.as_ref(), size.0, Some(size))
                            .map_err(|e| image_error(&source_path(s), e))?
                            .expect("a picture");
                        content.extend_from_slice(b"q ");
                        cm(&mut content, &[1.0, 0.0, 0.0, 1.0, size.0 / 2.0, size.1 / 2.0]);
                        content.extend_from_slice(&item.draw);
                        content.extend_from_slice(b"Q\n");
                        res.extend(item.resources);
                    }
                }
                content.extend_from_slice(b"Q\n");
                let k = form_object_in(&mut extras, StampKind::Background, size, FormSpec { content, resources: resources_of(&res) }, oc);
                forms.push((key, k));
                k
            }
        };
        place(&mut extras, &doc, p, p, &g, StampKind::Background, false, form);
    }
    finish(doc, extra, extras, list.len(), false, None, out, opts, output, progress)
}

/// Headers and footers (and page numbers, and Bates numbers when
/// `hf.bates` is given).
pub fn add_header_footer(doc: Doc, hf: &HeaderFooter, out: &Path, opts: &Options, progress: &Progress) -> Result<StampOutcome, EditError> {
    crate::legacy(add_header_footer_out(doc, hf, out, opts, &crate::Output::default(), progress), out)
}

/// [`add_header_footer`] writing the file as `output` says.
pub fn add_header_footer_out(
    doc: Doc,
    hf: &HeaderFooter,
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<StampOutcome, crate::ProcessError> {
    add_header_footer_ex(doc, hf, &StampOptions::default(), out, opts, output, progress)
}

/// [`add_header_footer_out`] with more settings ([`StampOptions::total_pages`]
/// for previews, [`StampOptions::layer`]).
pub fn add_header_footer_ex(
    doc: Doc,
    hf: &HeaderFooter,
    more: &StampOptions,
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<StampOutcome, crate::ProcessError> {
    let mut extras = Extras::default();
    let next = header_footer_extras(&doc, hf, more, &mut extras)?;
    let missing = next.1;
    let stamped = next.2;
    finish(doc, None, extras, stamped, missing, hf.bates.as_ref().map(|_| next.0), out, opts, output, progress)
}

/// The header and footer forms of `hf` on `doc`; (next Bates number,
/// missing glyphs, pages stamped).
fn header_footer_extras(doc: &Doc, hf: &HeaderFooter, more: &StampOptions, extras: &mut Extras) -> Result<(u64, bool, usize), EditError> {
    let n = doc.page_count();
    let oc = layer_of(extras, more);
    let pages = hf.pages.pages(n);
    let Some(&first) = pages.first() else { return Ok((hf.bates.as_ref().map_or(0, |b| b.start), false, 0)) };
    let labels = crate::writer::extras::page_label_texts(doc);
    let file = hf.file_name.clone().unwrap_or_else(|| doc.path().file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default());
    let date = hf.date.unwrap_or_else(StampDate::now_utc);
    let kind = if hf.bates.is_some() { StampKind::Bates } else { StampKind::HeaderFooter };
    let mut bates = hf.bates.as_ref().map_or(0, |b| b.start);
    // Every text first: one font for all of them.
    let mut texts: Vec<(usize, [Option<String>; 6])> = Vec::new();
    for &p in &pages {
        let k = Tokens {
            page: hf.start + (p - first) as u64,
            pages: more.total_pages.unwrap_or(hf.start + (n - 1 - first) as u64),
            label: labels.get(p).map_or("", String::as_str),
            date,
            date_format: &hf.date_format,
            file: &file,
            bates: hf.bates.as_ref().map(|b| bates_text(b, bates)).unwrap_or_default(),
        };
        bates += 1;
        let slots: Vec<Option<String>> = hf.header.iter().chain(hf.footer.iter()).map(|s| s.as_ref().map(|t| expand(t, &k))).collect();
        texts.push((p, [slots[0].clone(), slots[1].clone(), slots[2].clone(), slots[3].clone(), slots[4].clone(), slots[5].clone()]));
    }
    let all: Vec<&str> = texts.iter().flat_map(|t| t.1.iter().flatten().map(String::as_str)).collect();
    let font = TextFont::new(hf.style.font, &all);
    let fk = font.object(extras);
    let size = hf.style.size;
    let (asc, desc) = font.metrics(size);
    let (mt, mr, mb, ml) = hf.margins;
    for (p, slots) in &texts {
        let Some(g) = PageGeometry::of(doc, *p) else { continue };
        let (w, h) = g.size();
        let mut content = Vec::new();
        color(&mut content, hf.style.color, "rg");
        for (i, s) in slots.iter().enumerate() {
            let Some(s) = s.as_ref().filter(|s| !s.is_empty()) else { continue };
            let line = s.replace('\n', " ");
            let tw = font.width(&line, size);
            let x = match i % 3 {
                0 => ml,
                1 => (w - tw) / 2.0,
                _ => w - mr - tw,
            };
            let y = if i < 3 { h - mt - asc } else { mb + desc };
            font.show(&mut content, "F0", size, x, y, &line);
        }
        let res = resources_of(&[(b"Font".to_vec(), b"F0".to_vec(), Obj::Ref(fk))]);
        let form = form_object_in(extras, kind, (w, h), FormSpec { content, resources: res }, oc);
        place(extras, doc, *p, *p, &g, kind, true, form);
    }
    Ok((bates, font.missing, texts.len()))
}

/// Bates numbering over several files, in order: each (input, output)
/// pair is stamped with `hf` (its `bates` must be given), the numbers going
/// on from file to file. Returns each file's outcome; the last
/// `next_bates` is the number after the last page.
pub fn bates_number(files: &[(PathBuf, PathBuf)], hf: &HeaderFooter, opts: &Options, progress: &Progress) -> Result<Vec<StampOutcome>, EditError> {
    let at = files.first().map_or_else(PathBuf::new, |f| f.1.clone());
    crate::legacy(bates_number_out(files, hf, opts, &crate::Output::default(), progress), &at)
}

/// [`bates_number`] writing each file as `output` says (`Keep`: each file
/// encrypted as its input is).
pub fn bates_number_out(
    files: &[(PathBuf, PathBuf)],
    hf: &HeaderFooter,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<Vec<StampOutcome>, crate::ProcessError> {
    let mut hf = hf.clone();
    if hf.bates.is_none() {
        hf.bates = Some(Bates { prefix: String::new(), suffix: String::new(), digits: 6, start: 1 });
    }
    if hf.header.iter().chain(&hf.footer).all(Option::is_none) {
        hf.footer[2] = Some("{bates}".into());
    }
    let mut out = Vec::new();
    for (src, dst) in files {
        let doc = Doc::open_with(src, opts.password())?;
        let o = add_header_footer_out(doc, &hf, dst, opts, output, progress)?;
        if let (Some(b), Some(next)) = (hf.bates.as_mut(), o.next_bates) {
            b.start = next;
        }
        out.push(o);
    }
    Ok(out)
}

// ---------------------------------------------------------- finding them

/// A stamp found on a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundStamp {
    pub page: usize,
    pub kind: StampKind,
    /// The content stream drawing it, and the XObjects it draws.
    stream: Option<ObjectIdentifier>,
    names: Vec<Vec<u8>>,
}

/// The kind of a stamp stream's data (`q /PDFRUST << /Kind /X >> BDC`).
fn stamp_kind(data: &[u8]) -> Option<StampKind> {
    let rest = data.strip_prefix(b"q /PDFRUST << /Kind /")?;
    let end = rest.iter().position(|c| !c.is_ascii_alphanumeric())?;
    StampKind::of(&rest[..end])
}

/// The stamps PDFRUST added to `doc`.
pub fn find_stamps(doc: &Doc) -> Vec<FoundStamp> {
    let mut out = Vec::new();
    for page in 0..doc.page_count() {
        for (id, data) in page_contents(doc, page) {
            let Some(kind) = stamp_kind(&data) else { continue };
            let mut names = Vec::new();
            let mut it = UntypedIter::new(&data);
            while let Some(i) = it.next() {
                if &**i.operator == b"Do".as_slice() {
                    if let Some(n) = i.operands().last().and_then(|o| o.clone().into_name()) {
                        names.push(n.to_vec());
                    }
                }
            }
            out.push(FoundStamp { page, kind, stream: id, names });
        }
    }
    out
}

/// `doc` without the stamps of `kinds` that PDFRUST added (`&[]`: all).
pub fn remove_stamps(doc: Doc, kinds: &[StampKind], out: &Path, opts: &Options, progress: &Progress) -> Result<StampOutcome, EditError> {
    crate::legacy(remove_stamps_out(doc, kinds, out, opts, &crate::Output::default(), progress), out)
}

/// [`remove_stamps`] writing the file as `output` says.
pub fn remove_stamps_out(
    doc: Doc,
    kinds: &[StampKind],
    out: &Path,
    opts: &Options,
    output: &crate::Output,
    progress: &Progress,
) -> Result<StampOutcome, crate::ProcessError> {
    let found = find_stamps(&doc);
    let mut extras = Extras::default();
    let mut removed = 0;
    for page in 0..doc.page_count() {
        let here: Vec<&FoundStamp> = found.iter().filter(|f| f.page == page).collect();
        let (gone, stay): (Vec<&FoundStamp>, Vec<&FoundStamp>) = here.into_iter().partition(|f| kinds.is_empty() || kinds.contains(&f.kind));
        if gone.is_empty() {
            continue;
        }
        removed += 1;
        let e = extras.page(page);
        for f in &gone {
            e.drop_contents.extend(f.stream);
            for n in &f.names {
                e.drop_resources.push((b"XObject".to_vec(), n.clone()));
            }
        }
        if stay.is_empty() {
            // The q/Q around the content went in with the stamps.
            let contents = page_contents(&doc, page);
            let qs: Vec<ObjectIdentifier> = contents.iter().filter(|c| c.1 == WRAP_Q).filter_map(|c| c.0).collect();
            let ends: Vec<ObjectIdentifier> = contents.iter().filter(|c| c.1 == WRAP_END).filter_map(|c| c.0).collect();
            let k = qs.len().min(ends.len());
            e.drop_contents.extend(qs.iter().take(k));
            e.drop_contents.extend(ends.iter().rev().take(k));
        }
    }
    finish(doc, None, extras, removed, false, None, out, opts, output, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_encoded_with_standard_font_widths() {
        // WinAnsi text: the standard font, one byte per character.
        let f = TextFont::new(StampFont::default(), &["Aš ž€"]);
        assert!(!f.missing);
        assert_eq!(f.encode("Aš ž€"), vec![b'A', 0x9a, b' ', 0x9e, 0x80]);
        // Helvetica: A 667, scaron 500, space 278.
        assert!((f.width("Aš ", 1000.0) - 1445.0).abs() < 1e-9);
        let c = TextFont::new(StampFont { family: FontFamily::Courier, bold: true, italic: false }, &["xy"]);
        assert_eq!(c.width("xy", 10.0), 12.0);
        // Other scripts: an embedded system font (two bytes per glyph)
        // where the system has one.
        let f = TextFont::new(StampFont::default(), &["Ač Ж"]);
        if f.inner.kind() == fonts::FontKind::Embedded {
            assert!(!f.missing);
            assert_eq!(f.encode("Ač Ж").len(), 8);
            assert!(f.width("Ж", 10.0) > 0.0);
        }
    }

    #[test]
    fn tokens_and_dates() {
        let d = StampDate { year: 2026, month: 3, day: 7, hour: 9, minute: 5, second: 0 };
        assert_eq!(d.format("%d.%m.%Y %H:%M %%"), "07.03.2026 09:05 %");
        let k = Tokens { page: 3, pages: 10, label: "iii", date: d, date_format: "%Y", file: "a.pdf", bates: bates_text(&Bates { prefix: "AB".into(), suffix: "-X".into(), digits: 6, start: 0 }, 42) };
        assert_eq!(expand("{page}/{pages} {label} {date} {date:%m} {file} {bates} {x}", &k), "3/10 iii 2026 03 a.pdf AB000042-X {x}");
        assert_eq!(stamp_kind(b"q /PDFRUST << /Kind /Bates >> BDC 1 0 0 1 0 0 cm /PdfrustStamp0 Do EMC Q"), Some(StampKind::Bates));
    }
}
