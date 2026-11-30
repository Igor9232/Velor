//! The generic editing model: every common annotation of a page read into
//! typed properties ([`Annotation`], page space), precise hit testing,
//! handles, and edits ([`AnnotEdit`]) that change the properties and draw
//! the appearance again. Each change is a value ([`AnnotOp`]) that can be
//! run again on a session made from the file: the application's undo
//! replays the steps before the one taken back, which gives the same
//! objects with the same numbers.
//!
//! Geometry and lengths are in page space (points, `/UserUnit` applied, y
//! down, as `PageGeo` defines it); the dictionaries hold user space.

use std::sync::Arc;

use pdfrust_core::kurbo::{Affine, Point, Rect, Vec2};

use crate::incr::pdf_date_now;
use crate::link::{LinkStyle, LinkTarget};
use crate::obj::{decode_text, Dict, Id, Obj};
use crate::redact::RedactStyle;
use crate::session::{EditSession, PageGeo};
use crate::shapes::MeasureScale;
use crate::stamp::StampLook;

/// Annotation subtypes (ISO 32000-2, 12.5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Subtype {
    Text,
    Link,
    FreeText,
    Line,
    Square,
    Circle,
    Polygon,
    PolyLine,
    Highlight,
    Underline,
    Squiggly,
    StrikeOut,
    Caret,
    Stamp,
    Ink,
    Popup,
    FileAttachment,
    Sound,
    Redact,
    Widget,
    /// Any other (`Annotation::subtype_name` has its name).
    Other,
}

impl Subtype {
    pub fn from_name(n: &str) -> Subtype {
        match n {
            "Text" => Subtype::Text,
            "Link" => Subtype::Link,
            "FreeText" => Subtype::FreeText,
            "Line" => Subtype::Line,
            "Square" => Subtype::Square,
            "Circle" => Subtype::Circle,
            "Polygon" => Subtype::Polygon,
            "PolyLine" => Subtype::PolyLine,
            "Highlight" => Subtype::Highlight,
            "Underline" => Subtype::Underline,
            "Squiggly" => Subtype::Squiggly,
            "StrikeOut" => Subtype::StrikeOut,
            "Caret" => Subtype::Caret,
            "Stamp" => Subtype::Stamp,
            "Ink" => Subtype::Ink,
            "Popup" => Subtype::Popup,
            "FileAttachment" => Subtype::FileAttachment,
            "Sound" => Subtype::Sound,
            "Redact" => Subtype::Redact,
            "Widget" => Subtype::Widget,
            _ => Subtype::Other,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Subtype::Text => "Text",
            Subtype::Link => "Link",
            Subtype::FreeText => "FreeText",
            Subtype::Line => "Line",
            Subtype::Square => "Square",
            Subtype::Circle => "Circle",
            Subtype::Polygon => "Polygon",
            Subtype::PolyLine => "PolyLine",
            Subtype::Highlight => "Highlight",
            Subtype::Underline => "Underline",
            Subtype::Squiggly => "Squiggly",
            Subtype::StrikeOut => "StrikeOut",
            Subtype::Caret => "Caret",
            Subtype::Stamp => "Stamp",
            Subtype::Ink => "Ink",
            Subtype::Popup => "Popup",
            Subtype::FileAttachment => "FileAttachment",
            Subtype::Sound => "Sound",
            Subtype::Redact => "Redact",
            Subtype::Widget => "Widget",
            Subtype::Other => "",
        }
    }

    /// Markup annotations (12.5.6.2): they have an author, comments, replies.
    pub fn is_markup(self) -> bool {
        !matches!(self, Subtype::Link | Subtype::Popup | Subtype::Widget | Subtype::Other)
    }

    /// Text markup over quadrilaterals.
    pub fn is_text_markup(self) -> bool {
        matches!(self, Subtype::Highlight | Subtype::Underline | Subtype::Squiggly | Subtype::StrikeOut)
    }
}

/// Line ending styles (`/LE`, Table 179).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LineEnding {
    #[default]
    None,
    Square,
    Circle,
    Diamond,
    OpenArrow,
    ClosedArrow,
    Butt,
    ROpenArrow,
    RClosedArrow,
    Slash,
}

impl LineEnding {
    pub const ALL: [LineEnding; 10] = [
        LineEnding::None,
        LineEnding::Square,
        LineEnding::Circle,
        LineEnding::Diamond,
        LineEnding::OpenArrow,
        LineEnding::ClosedArrow,
        LineEnding::Butt,
        LineEnding::ROpenArrow,
        LineEnding::RClosedArrow,
        LineEnding::Slash,
    ];

    pub fn name(self) -> &'static str {
        match self {
            LineEnding::None => "None",
            LineEnding::Square => "Square",
            LineEnding::Circle => "Circle",
            LineEnding::Diamond => "Diamond",
            LineEnding::OpenArrow => "OpenArrow",
            LineEnding::ClosedArrow => "ClosedArrow",
            LineEnding::Butt => "Butt",
            LineEnding::ROpenArrow => "ROpenArrow",
            LineEnding::RClosedArrow => "RClosedArrow",
            LineEnding::Slash => "Slash",
        }
    }

    pub fn from_name(n: &[u8]) -> LineEnding {
        LineEnding::ALL.into_iter().find(|e| e.name().as_bytes() == n).unwrap_or_default()
    }

    /// A closed figure (filled with the interior colour).
    pub fn is_closed(self) -> bool {
        matches!(self, LineEnding::Square | LineEnding::Circle | LineEnding::Diamond | LineEnding::ClosedArrow | LineEnding::RClosedArrow)
    }
}

/// Border styles (`/BS /S`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BorderStyle {
    #[default]
    Solid,
    Dashed,
    Beveled,
    Inset,
    Underline,
}

impl BorderStyle {
    pub fn code(self) -> &'static str {
        match self {
            BorderStyle::Solid => "S",
            BorderStyle::Dashed => "D",
            BorderStyle::Beveled => "B",
            BorderStyle::Inset => "I",
            BorderStyle::Underline => "U",
        }
    }

    fn from_code(c: &[u8]) -> BorderStyle {
        match c {
            b"D" => BorderStyle::Dashed,
            b"B" => BorderStyle::Beveled,
            b"I" => BorderStyle::Inset,
            b"U" => BorderStyle::Underline,
            _ => BorderStyle::Solid,
        }
    }
}

/// The border of an annotation (`/BS`, `/Border`, `/BE`). Lengths in
/// points (page space).
#[derive(Debug, Clone, PartialEq)]
pub struct Border {
    pub width: f64,
    pub style: BorderStyle,
    /// Dash and gap lengths for [`BorderStyle::Dashed`].
    pub dash: Vec<f64>,
    /// A cloudy border (`/BE /S /C`) of this intensity (0..2).
    pub cloudy: Option<f64>,
}

impl Default for Border {
    fn default() -> Self {
        Border { width: 1.0, style: BorderStyle::Solid, dash: vec![3.0], cloudy: None }
    }
}

impl Border {
    pub fn solid(width: f64) -> Self {
        Border { width, ..Default::default() }
    }

    pub fn dashed(width: f64, dash: &[f64]) -> Self {
        Border { width, style: BorderStyle::Dashed, dash: dash.to_vec(), cloudy: None }
    }

    pub fn cloudy(width: f64, intensity: f64) -> Self {
        Border { width, cloudy: Some(intensity), ..Default::default() }
    }

    /// The dash pattern to draw with (empty: solid).
    pub(crate) fn pattern(&self, scale: f64) -> Vec<f64> {
        if self.style == BorderStyle::Dashed && self.cloudy.is_none() {
            let d: Vec<f64> = self.dash.iter().map(|v| v * scale).filter(|v| *v > 0.0).collect();
            if d.is_empty() {
                vec![3.0 * scale]
            } else {
                d
            }
        } else {
            Vec::new()
        }
    }
}

/// Leader lines of a line annotation (`/LL`, `/LLE`, `/LLO`), points.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Leader {
    /// Length of the leader lines; the line is drawn this far from its end
    /// points (positive: clockwise from the direction start -> end, as the
    /// file's user space has it).
    pub length: f64,
    /// How far the leader lines extend beyond the line.
    pub extension: f64,
    /// Gap between the end points and the leader lines.
    pub offset: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FontFamily {
    #[default]
    Helvetica,
    Times,
    Courier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

impl Align {
    pub fn q(self) -> i64 {
        match self {
            Align::Left => 0,
            Align::Center => 1,
            Align::Right => 2,
        }
    }

    pub fn from_q(q: i64) -> Align {
        match q {
            1 => Align::Center,
            2 => Align::Right,
            _ => Align::Left,
        }
    }

    pub(crate) fn css(self) -> &'static str {
        match self {
            Align::Left => "left",
            Align::Center => "center",
            Align::Right => "right",
        }
    }
}

/// How the text of a text-bearing annotation looks (`/DA`, `/DS`, `/Q`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    pub family: FontFamily,
    pub bold: bool,
    pub italic: bool,
    /// Points.
    pub size: f64,
    pub color: [f32; 3],
    pub align: Align,
}

impl Default for TextStyle {
    fn default() -> Self {
        TextStyle { family: FontFamily::Helvetica, bold: false, italic: false, size: 12.0, color: [0.0, 0.0, 0.0], align: Align::Left }
    }
}

impl TextStyle {
    pub(crate) fn std_font(&self) -> crate::font::StdFont {
        let family = match self.family {
            FontFamily::Helvetica => crate::font::Family::Helvetica,
            FontFamily::Times => crate::font::Family::Times,
            FontFamily::Courier => crate::font::Family::Courier,
        };
        crate::font::StdFont { family, bold: self.bold, italic: self.italic }
    }

    /// The form resource name of the font (`/Helv`, `/TiBo`, ...), as `/DA`
    /// names it.
    pub(crate) fn da_name(&self) -> &'static str {
        match (self.family, self.bold, self.italic) {
            (FontFamily::Helvetica, false, false) => "Helv",
            (FontFamily::Helvetica, true, false) => "HeBo",
            (FontFamily::Helvetica, false, true) => "HeOb",
            (FontFamily::Helvetica, true, true) => "HeBO",
            (FontFamily::Times, false, false) => "TiRo",
            (FontFamily::Times, true, false) => "TiBo",
            (FontFamily::Times, false, true) => "TiIt",
            (FontFamily::Times, true, true) => "TiBI",
            (FontFamily::Courier, false, false) => "Cour",
            (FontFamily::Courier, true, false) => "CoBo",
            (FontFamily::Courier, false, true) => "CoOb",
            (FontFamily::Courier, true, true) => "CoBO",
        }
    }

    pub(crate) fn css_family(&self) -> &'static str {
        match self.family {
            FontFamily::Helvetica => "Helvetica,sans-serif",
            FontFamily::Times => "Times New Roman,serif",
            FontFamily::Courier => "Courier New,monospace",
        }
    }
}

/// The geometry of an annotation, page space.
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// Only its rectangle (notes, file attachments, unknown types).
    Rect,
    /// A box: the centre line of a square's or circle's border, a caret's
    /// figure, a free text's or stamp's box. For rotated boxes (free text,
    /// stamps) this is the box before [`Annotation::rotation`], about its
    /// centre.
    Box { inner: Rect },
    /// Text markup quadrilaterals (upper left, upper right, lower left,
    /// lower right of the text as the page shows it).
    Quads(Vec<[Point; 4]>),
    Line { start: Point, end: Point },
    /// Polygon (closed) or polyline vertices.
    Path { points: Vec<Point>, closed: bool },
    Ink(Vec<Vec<Point>>),
}

/// An annotation of a page with its properties (page space).
#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    pub id: Id,
    pub page: usize,
    /// Position in the page's `/Annots` (drawing order).
    pub index: usize,
    pub subtype: Subtype,
    pub subtype_name: String,
    /// `/IT` (e.g. `FreeTextCallout`, `LineDimension`).
    pub intent: Option<String>,
    /// Bounding box (`/Rect`), page space.
    pub rect: Rect,
    pub shape: Shape,
    /// Callout line of a free text: tip, (knee), the point at the box.
    pub callout: Vec<Point>,
    /// Rotation in degrees, counter-clockwise as shown, about the box's
    /// centre (free text and stamps).
    pub rotation: f64,
    /// Border / line / text-markup colour (`/C`; for free text the colour
    /// of its border).
    pub color: Option<[f32; 3]>,
    /// Fill colour (`/IC`; for free text its background, `/C`).
    pub interior: Option<[f32; 3]>,
    /// `/CA`.
    pub opacity: f32,
    pub border: Border,
    /// `/LE` of lines, polylines and callouts.
    pub endings: [LineEnding; 2],
    pub leader: Leader,
    /// A line's caption (`/Cap`) shows its contents; above the line
    /// (`/CP /Top`) or in it.
    pub caption: bool,
    pub caption_top: bool,
    pub text: Option<TextStyle>,
    pub author: String,
    pub subject: String,
    pub contents: String,
    pub rich_text: Option<String>,
    /// `/NM`.
    pub name: String,
    /// `/M` and `/CreationDate` as written (`D:...`).
    pub modified: String,
    pub created: String,
    pub flags: u32,
    /// `/Name`: the icon of a note, the name of a stamp.
    pub icon: Option<String>,
    pub in_reply_to: Option<Id>,
    /// `/RT`: `R` (a reply) or `Group`.
    pub reply_type: Option<String>,
    pub state_model: Option<String>,
    pub state: Option<String>,
    pub popup: Option<Id>,
    /// Measurement annotations: the scale (`/Measure`).
    pub measure: Option<MeasureScale>,
    pub redact: Option<RedactStyle>,
    pub link: Option<LinkTarget>,
    pub link_style: Option<LinkStyle>,
    /// A vector stamp made here (it can be drawn again).
    pub stamp: Option<StampLook>,
    /// This crate draws its appearance again after a change; otherwise
    /// the existing appearance is kept (fitted to the new rectangle).
    pub regenerable: bool,
}

/// Selection handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Handle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    /// A vertex of a line (0 start, 1 end), polygon or polyline.
    Vertex(usize),
    /// A point of a free text's callout line.
    Callout(usize),
}

impl Handle {
    pub const BOX: [Handle; 8] =
        [Handle::TopLeft, Handle::Top, Handle::TopRight, Handle::Right, Handle::BottomRight, Handle::Bottom, Handle::BottomLeft, Handle::Left];

    /// The handle's position on a unit box (x right, y down): 0, 0.5 or 1.
    fn unit(self) -> Option<(f64, f64)> {
        Some(match self {
            Handle::TopLeft => (0.0, 0.0),
            Handle::Top => (0.5, 0.0),
            Handle::TopRight => (1.0, 0.0),
            Handle::Right => (1.0, 0.5),
            Handle::BottomRight => (1.0, 1.0),
            Handle::Bottom => (0.5, 1.0),
            Handle::BottomLeft => (0.0, 1.0),
            Handle::Left => (0.0, 0.5),
            _ => return None,
        })
    }
}

/// Where a point hit an annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitPart {
    /// Its body (inside, on the line or stroke).
    Body,
    /// The border of an unfilled shape.
    Border,
}

/// Order in `/Annots`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Order {
    Front,
    Back,
    Forward,
    Backward,
}

/// A change to an annotation. Geometry in page space.
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotEdit {
    /// Move, resize or turn its geometry by `m` (page space). See
    /// [`Annotation::resize`], [`Annotation::moved`].
    Transform(Affine),
    /// Move one vertex (lines: 0 start, 1 end; polygons, polylines).
    MoveVertex { index: usize, to: Point },
    /// Move one point of a callout line.
    MoveCallout { index: usize, to: Point },
    /// Turn by degrees (counter-clockwise as shown): free text and stamps
    /// about their centre, lines, polygons and ink as their points.
    Rotate(f64),
    /// Set the rotation of free text or a stamp (degrees).
    SetRotation(f64),
    Color(Option<[f32; 3]>),
    Interior(Option<[f32; 3]>),
    Opacity(f32),
    Border(Border),
    BorderWidth(f64),
    BorderStyle(BorderStyle),
    Dash(Vec<f64>),
    Cloudy(Option<f64>),
    LineEndings(LineEnding, LineEnding),
    Leader(Leader),
    Caption { show: bool, top: bool },
    TextStyle(TextStyle),
    FontFamily(FontFamily, bool, bool),
    FontSize(f64),
    Align(Align),
    TextColor([f32; 3]),
    Author(String),
    Subject(String),
    Contents(String),
    /// Rich text (`/RC`, XHTML) as given (`None`: removed).
    RichText(Option<String>),
    /// Set or clear annotation flag bits (`crate::annot_flags`).
    Flag { flag: u32, on: bool },
    /// The note icon or stamp name (`/Name`).
    Icon(String),
    Measure(Option<MeasureScale>),
    Redact(RedactStyle),
    Link(LinkTarget),
    LinkStyle(LinkStyle),
}

impl AnnotEdit {
    /// Allowed on a locked annotation (`/F` Locked): its text, its flags.
    fn allowed_when_locked(&self) -> bool {
        matches!(self, AnnotEdit::Contents(_) | AnnotEdit::RichText(_) | AnnotEdit::Flag { .. })
    }
}

/// Distance from `p` to the segment `a`-`b`.
pub(crate) fn dist_seg(p: Point, a: Point, b: Point) -> f64 {
    let d = b - a;
    let l2 = d.hypot2();
    if l2 < 1e-12 {
        return (p - a).hypot();
    }
    let t = ((p - a).dot(d) / l2).clamp(0.0, 1.0);
    (p - (a + d * t)).hypot()
}

fn dist_polyline(p: Point, pts: &[Point], closed: bool) -> f64 {
    match pts.len() {
        0 => f64::INFINITY,
        1 => (p - pts[0]).hypot(),
        n => {
            let mut d = f64::INFINITY;
            for i in 0..n - 1 {
                d = d.min(dist_seg(p, pts[i], pts[i + 1]));
            }
            if closed {
                d = d.min(dist_seg(p, pts[n - 1], pts[0]));
            }
            d
        }
    }
}

pub(crate) fn point_in_polygon(p: Point, poly: &[Point]) -> bool {
    let mut inside = false;
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (poly[i], poly[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        j = i;
    }
    inside
}

pub(crate) fn bbox_of(points: impl IntoIterator<Item = Point>) -> Option<Rect> {
    let mut it = points.into_iter();
    let first = it.next()?;
    Some(it.fold(Rect::from_points(first, first), |r, p| r.union_pt(p)))
}

fn corners(r: Rect) -> [Point; 4] {
    [Point::new(r.x0, r.y0), Point::new(r.x1, r.y0), Point::new(r.x1, r.y1), Point::new(r.x0, r.y1)]
}

/// Visual counter-clockwise rotation by `deg` about `c` in page space (y
/// down).
pub(crate) fn rotate_shown(deg: f64, c: Point) -> Affine {
    Affine::rotate_about(-deg.to_radians(), c)
}

impl Annotation {
    pub fn is_locked(&self) -> bool {
        self.flags & crate::annot::flags::LOCKED as u32 != 0
    }

    pub fn is_hidden(&self) -> bool {
        self.flags & crate::annot::flags::HIDDEN as u32 != 0
    }

    /// A reply or state of another annotation (shown in the comment list,
    /// not on the page).
    pub fn is_reply(&self) -> bool {
        self.in_reply_to.is_some() && self.reply_type.as_deref() != Some("Group")
    }

    /// Turned with [`AnnotEdit::Rotate`].
    pub fn can_rotate(&self) -> bool {
        match self.subtype {
            Subtype::FreeText => self.callout.is_empty(),
            Subtype::Stamp => true,
            Subtype::Line | Subtype::Polygon | Subtype::PolyLine | Subtype::Ink => true,
            _ => false,
        }
    }

    /// Resized with the eight box handles.
    pub fn can_resize(&self) -> bool {
        !matches!(self.shape, Shape::Line { .. } | Shape::Quads(_)) && !(self.subtype == Subtype::Text)
    }

    /// The centre and size of the box the handles are on, and its rotation.
    fn frame(&self) -> (Point, (f64, f64), f64) {
        match &self.shape {
            Shape::Box { inner } => (inner.center(), (inner.width(), inner.height()), self.rotation),
            _ => {
                let b = self.geometry_bounds();
                (b.center(), (b.width(), b.height()), 0.0)
            }
        }
    }

    /// The bounds of the geometry (without border widths).
    pub fn geometry_bounds(&self) -> Rect {
        match &self.shape {
            Shape::Rect => self.rect,
            Shape::Box { inner } => {
                if self.rotation.rem_euclid(360.0) == 0.0 {
                    *inner
                } else {
                    let m = rotate_shown(self.rotation, inner.center());
                    bbox_of(corners(*inner).map(|p| m * p)).unwrap_or(*inner)
                }
            }
            Shape::Quads(q) => bbox_of(q.iter().flatten().copied()).unwrap_or(self.rect),
            Shape::Line { start, end } => Rect::from_points(*start, *end),
            Shape::Path { points, .. } => bbox_of(points.iter().copied()).unwrap_or(self.rect),
            Shape::Ink(s) => bbox_of(s.iter().flatten().copied()).unwrap_or(self.rect),
        }
    }

    /// The handles and where they are (page space).
    pub fn handles(&self) -> Vec<(Handle, Point)> {
        let mut out = Vec::new();
        match &self.shape {
            Shape::Line { start, end } => {
                out.push((Handle::Vertex(0), *start));
                out.push((Handle::Vertex(1), *end));
                return out;
            }
            Shape::Quads(_) => return out,
            _ => {}
        }
        if self.subtype == Subtype::Text {
            return out;
        }
        let (c, (w, h), rot) = self.frame();
        let m = rotate_shown(rot, c);
        for hd in Handle::BOX {
            let (u, v) = hd.unit().unwrap();
            out.push((hd, m * Point::new(c.x - w * 0.5 + u * w, c.y - h * 0.5 + v * h)));
        }
        if let Shape::Path { points, .. } = &self.shape {
            out.extend(points.iter().enumerate().map(|(i, p)| (Handle::Vertex(i), *p)));
        }
        out.extend(self.callout.iter().enumerate().map(|(i, p)| (Handle::Callout(i), *p)));
        out
    }

    /// The handle within `tol` of `p`.
    pub fn handle_at(&self, p: Point, tol: f64) -> Option<Handle> {
        // Vertices first: they sit on the box handles' lines.
        let hs = self.handles();
        hs.iter()
            .filter(|(h, _)| matches!(h, Handle::Vertex(_) | Handle::Callout(_)))
            .chain(hs.iter().filter(|(h, _)| !matches!(h, Handle::Vertex(_) | Handle::Callout(_))))
            .find(|(_, q)| (*q - p).hypot() <= tol)
            .map(|(h, _)| *h)
    }

    /// The edit for dragging `handle` to `to` (page space); `keep_aspect`
    /// keeps the proportions for corner handles.
    pub fn resize(&self, handle: Handle, to: Point, keep_aspect: bool) -> AnnotEdit {
        match handle {
            Handle::Vertex(index) => return AnnotEdit::MoveVertex { index, to },
            Handle::Callout(index) => return AnnotEdit::MoveCallout { index, to },
            _ => {}
        }
        let (c, (w, h), rot) = self.frame();
        let (u, v) = handle.unit().unwrap_or((1.0, 1.0));
        // In the box's own frame (unrotated, centred on c).
        let to_local = rotate_shown(rot, c).inverse();
        let q = to_local * to;
        let (x0, y0, x1, y1) = (c.x - w * 0.5, c.y - h * 0.5, c.x + w * 0.5, c.y + h * 0.5);
        let (mut nx0, mut ny0, mut nx1, mut ny1) = (x0, y0, x1, y1);
        if u == 0.0 {
            nx0 = q.x.min(x1 - 1.0);
        } else if u == 1.0 {
            nx1 = q.x.max(x0 + 1.0);
        }
        if v == 0.0 {
            ny0 = q.y.min(y1 - 1.0);
        } else if v == 1.0 {
            ny1 = q.y.max(y0 + 1.0);
        }
        let mut sx = if w > 1e-9 { (nx1 - nx0) / w } else { 1.0 };
        let mut sy = if h > 1e-9 { (ny1 - ny0) / h } else { 1.0 };
        if keep_aspect && u != 0.5 && v != 0.5 {
            let s = sx.max(sy);
            sx = s;
            sy = s;
            // Keep the opposite corner fixed.
            if u == 0.0 {
                nx0 = x1 - w * s;
            } else {
                nx1 = x0 + w * s;
            }
            if v == 0.0 {
                ny0 = y1 - h * s;
            } else {
                ny1 = y0 + h * s;
            }
        }
        let _ = (nx1, ny1);
        // Local: scale about the fixed side, then back into the turned frame.
        let fixed_x = if u == 0.0 { x1 } else { x0 };
        let fixed_y = if v == 0.0 { y1 } else { y0 };
        let fixed = Point::new(if u == 0.5 { c.x } else { fixed_x }, if v == 0.5 { c.y } else { fixed_y });
        let local = Affine::translate(fixed.to_vec2()) * Affine::scale_non_uniform(sx, sy) * Affine::translate(-fixed.to_vec2());
        let _ = (nx0, ny0);
        let m = rotate_shown(rot, c);
        AnnotEdit::Transform(m * local * m.inverse())
    }

    /// The edit for moving by `by` (page space).
    pub fn moved(&self, by: Vec2) -> AnnotEdit {
        AnnotEdit::Transform(Affine::translate(by))
    }

    /// Whether `p` (page space) is on the annotation, within `tol` points:
    /// on its quadrilaterals, near its line, stroke or path, inside a
    /// filled shape or near an unfilled shape's border, inside a box.
    pub fn hit(&self, p: Point, tol: f64) -> Option<HitPart> {
        let w = self.border.width.max(0.0) * 0.5 + tol;
        match &self.shape {
            Shape::Quads(qs) => {
                let inflated = |q: &[Point; 4]| -> bool {
                    let poly = [q[0], q[1], q[3], q[2]];
                    point_in_polygon(p, &poly) || dist_polyline(p, &poly, true) <= tol
                };
                qs.iter().any(inflated).then_some(HitPart::Body)
            }
            Shape::Line { start, end } => {
                let (a, b) = self.drawn_line(*start, *end);
                let mut d = dist_seg(p, a, b);
                if self.leader.length != 0.0 {
                    d = d.min(dist_seg(p, *start, a)).min(dist_seg(p, *end, b));
                }
                let ending = crate::draw::ending_size(self.border.width) * 0.5;
                let near_end = (p - a).hypot() <= ending + tol || (p - b).hypot() <= ending + tol;
                (d <= w || near_end && self.endings.iter().any(|e| *e != LineEnding::None)).then_some(HitPart::Body)
            }
            Shape::Path { points, closed } => {
                if *closed && self.interior.is_some() && point_in_polygon(p, points) {
                    return Some(HitPart::Body);
                }
                let reach = self.border.cloudy.map_or(0.0, |i| crate::draw::cloud_reach(i, self.border.width));
                (dist_polyline(p, points, *closed) <= w + reach).then_some(HitPart::Border)
            }
            Shape::Ink(strokes) => strokes.iter().any(|s| dist_polyline(p, s, false) <= w).then_some(HitPart::Body),
            Shape::Box { inner } => {
                let local = rotate_shown(self.rotation, inner.center()).inverse() * p;
                match self.subtype {
                    Subtype::Square | Subtype::Circle => {
                        let reach = self.border.cloudy.map_or(0.0, |i| crate::draw::cloud_reach(i, self.border.width));
                        let filled = self.interior.is_some();
                        if self.subtype == Subtype::Square {
                            let inside = inner.contains(local);
                            if filled && inside {
                                return Some(HitPart::Body);
                            }
                            let d = dist_polyline(local, &corners(*inner), true);
                            (d <= w + reach).then_some(HitPart::Border)
                        } else {
                            let c = inner.center();
                            let (a, b) = ((inner.width() * 0.5).max(1e-6), (inner.height() * 0.5).max(1e-6));
                            let r = (((local.x - c.x) / a).powi(2) + ((local.y - c.y) / b).powi(2)).sqrt();
                            if filled && r <= 1.0 {
                                return Some(HitPart::Body);
                            }
                            ((r - 1.0).abs() * a.min(b) <= w + reach).then_some(HitPart::Border)
                        }
                    }
                    _ => {
                        if inner.inflate(tol, tol).contains(local) {
                            Some(HitPart::Body)
                        } else if !self.callout.is_empty() && dist_polyline(p, &self.callout, false) <= w {
                            Some(HitPart::Body)
                        } else {
                            None
                        }
                    }
                }
            }
            Shape::Rect => self.rect.inflate(tol, tol).contains(p).then_some(HitPart::Body),
        }
    }

    /// The line as drawn: moved by the leader length.
    pub(crate) fn drawn_line(&self, a: Point, b: Point) -> (Point, Point) {
        if self.leader.length == 0.0 {
            return (a, b);
        }
        // Clockwise from a->b in user space (y up) is counter-clockwise
        // in page space when the page is not mirrored; use the page's own
        // orientation through the flip: page space is y down, so the
        // clockwise perpendicular in user space is (-dy, dx) here.
        let d = b - a;
        let l = d.hypot().max(1e-9);
        let n = Vec2::new(-d.y, d.x) / l;
        (a + n * self.leader.length, b + n * self.leader.length)
    }

    /// Apply `edit` to the properties (no document change).
    pub(crate) fn apply(&mut self, edit: &AnnotEdit) -> Result<(), String> {
        match edit {
            AnnotEdit::Transform(m) => self.transform(*m),
            AnnotEdit::MoveVertex { index, to } => match &mut self.shape {
                Shape::Line { start, end } => match index {
                    0 => *start = *to,
                    1 => *end = *to,
                    _ => return Err("no such vertex".into()),
                },
                Shape::Path { points, .. } => *points.get_mut(*index).ok_or("no such vertex")? = *to,
                _ => return Err("this annotation has no vertices".into()),
            },
            AnnotEdit::MoveCallout { index, to } => *self.callout.get_mut(*index).ok_or("no such callout point")? = *to,
            AnnotEdit::Rotate(deg) => {
                if !self.can_rotate() {
                    return Err("this annotation cannot be rotated".into());
                }
                match self.shape {
                    Shape::Box { .. } => self.rotation = (self.rotation + deg).rem_euclid(360.0),
                    _ => {
                        let c = self.geometry_bounds().center();
                        self.transform(rotate_shown(*deg, c));
                    }
                }
            }
            AnnotEdit::SetRotation(deg) => {
                if !matches!(self.shape, Shape::Box { .. }) || !self.can_rotate() {
                    return Err("this annotation cannot be rotated".into());
                }
                self.rotation = deg.rem_euclid(360.0);
            }
            AnnotEdit::Color(c) => self.color = *c,
            AnnotEdit::Interior(c) => self.interior = *c,
            AnnotEdit::Opacity(o) => self.opacity = o.clamp(0.0, 1.0),
            AnnotEdit::Border(b) => self.border = b.clone(),
            AnnotEdit::BorderWidth(w) => self.border.width = w.max(0.0),
            AnnotEdit::BorderStyle(s) => self.border.style = *s,
            AnnotEdit::Dash(d) => {
                self.border.dash = d.clone();
                self.border.style = BorderStyle::Dashed;
            }
            AnnotEdit::Cloudy(c) => self.border.cloudy = *c,
            AnnotEdit::LineEndings(a, b) => self.endings = [*a, *b],
            AnnotEdit::Leader(l) => self.leader = *l,
            AnnotEdit::Caption { show, top } => {
                self.caption = *show;
                self.caption_top = *top;
            }
            AnnotEdit::TextStyle(t) => self.text = Some(*t),
            AnnotEdit::FontFamily(f, bold, italic) => {
                let t = self.text.get_or_insert_with(TextStyle::default);
                t.family = *f;
                t.bold = *bold;
                t.italic = *italic;
            }
            AnnotEdit::FontSize(s) => self.text.get_or_insert_with(TextStyle::default).size = s.max(1.0),
            AnnotEdit::Align(a) => self.text.get_or_insert_with(TextStyle::default).align = *a,
            AnnotEdit::TextColor(c) => self.text.get_or_insert_with(TextStyle::default).color = *c,
            AnnotEdit::Author(a) => self.author = crate::font::nfc(a),
            AnnotEdit::Subject(a) => self.subject = crate::font::nfc(a),
            AnnotEdit::Contents(a) => {
                self.contents = crate::font::nfc(a);
                // A rich text version would be shown instead: made again
                // from the text (free text), else dropped.
                self.rich_text = None;
            }
            AnnotEdit::RichText(r) => self.rich_text = r.clone(),
            AnnotEdit::Flag { flag, on } => {
                if *on {
                    self.flags |= flag;
                } else {
                    self.flags &= !flag;
                }
            }
            AnnotEdit::Icon(n) => self.icon = Some(n.clone()),
            AnnotEdit::Measure(m) => self.measure = m.clone(),
            AnnotEdit::Redact(r) => self.redact = Some(r.clone()),
            AnnotEdit::Link(t) => self.link = Some(t.clone()),
            AnnotEdit::LinkStyle(t) => self.link_style = Some(*t),
        }
        if self.subtype == Subtype::Stamp && matches!(self.shape, Shape::Box { .. }) {
            self.rect = self.geometry_bounds();
        }
        Ok(())
    }

    /// Transform the geometry by `m` (page space).
    fn transform(&mut self, m: Affine) {
        let map = |v: &mut Vec<Point>| v.iter_mut().for_each(|p| *p = m * *p);
        match &mut self.shape {
            Shape::Rect => {
                if self.subtype == Subtype::Text || self.flags & crate::annot::flags::NO_ZOOM as u32 != 0 {
                    // Notes keep their size: the corner moves.
                    let tl = m * Point::new(self.rect.x0, self.rect.y0);
                    self.rect = Rect::new(tl.x, tl.y, tl.x + self.rect.width(), tl.y + self.rect.height());
                } else {
                    self.rect = bbox_of(corners(self.rect).map(|p| m * p)).unwrap_or(self.rect);
                }
            }
            Shape::Box { inner } if !(self.subtype == Subtype::FreeText && self.callout.is_empty() || self.subtype == Subtype::Stamp) => {
                // A box that does not turn: the bounds of where it goes.
                *inner = bbox_of(corners(*inner).map(|p| m * p)).unwrap_or(*inner);
            }
            Shape::Box { inner } => {
                let c = inner.center();
                let rad = (-self.rotation).to_radians();
                let ex = Vec2::new(rad.cos(), rad.sin());
                let ey = Vec2::new(-rad.sin(), rad.cos());
                let lin = Affine::new({
                    let k = m.as_coeffs();
                    [k[0], k[1], k[2], k[3], 0.0, 0.0]
                });
                let (mx, my) = ((lin * ex.to_point()).to_vec2(), (lin * ey.to_point()).to_vec2());
                let (w, h) = (inner.width() * mx.hypot(), inner.height() * my.hypot());
                let nc = m * c;
                *inner = Rect::new(nc.x - w * 0.5, nc.y - h * 0.5, nc.x + w * 0.5, nc.y + h * 0.5);
                if self.can_rotate() {
                    let turned = mx.y.atan2(mx.x) - ex.y.atan2(ex.x);
                    if turned.abs() > 1e-9 {
                        self.rotation = (self.rotation - turned.to_degrees()).rem_euclid(360.0);
                        // Remove float noise around whole degrees.
                        let r = self.rotation.round();
                        if (self.rotation - r).abs() < 1e-6 {
                            self.rotation = r % 360.0;
                        }
                    }
                }
            }
            Shape::Quads(q) => q.iter_mut().flatten().for_each(|p| *p = m * *p),
            Shape::Line { start, end } => {
                *start = m * *start;
                *end = m * *end;
            }
            Shape::Path { points, .. } => map(points),
            Shape::Ink(strokes) => strokes.iter_mut().for_each(map),
        }
        map(&mut self.callout);
        match self.shape {
            Shape::Rect => {}
            Shape::Box { .. } if self.subtype == Subtype::Stamp => self.rect = self.geometry_bounds(),
            _ => self.rect = bbox_of(corners(self.rect).map(|p| m * p)).unwrap_or(self.rect),
        }
    }
}

// --------------------------------------------------------------- reading

/// Reading entries of a dictionary through the session (references
/// resolved).
pub(crate) struct Rd<'a> {
    pub s: &'a EditSession,
    pub d: &'a Dict,
}

impl Rd<'_> {
    pub fn obj(&self, k: &str) -> Option<Obj> {
        self.d.get(k).and_then(|o| self.s.resolve(o))
    }

    pub fn f(&self, k: &str) -> Option<f64> {
        self.obj(k).and_then(|o| o.as_f64()).filter(|v| v.is_finite())
    }

    pub fn nums(&self, k: &str) -> Vec<f64> {
        match self.obj(k) {
            Some(Obj::Array(a)) => a.iter().filter_map(|x| self.s.resolve(x).and_then(|x| x.as_f64())).collect(),
            _ => Vec::new(),
        }
    }

    pub fn text(&self, k: &str) -> Option<String> {
        match self.obj(k) {
            Some(Obj::Str(s)) => Some(decode_text(&s)),
            _ => None,
        }
    }

    pub fn name(&self, k: &str) -> Option<String> {
        match self.obj(k) {
            Some(Obj::Name(n)) => Some(String::from_utf8_lossy(&n).into_owned()),
            _ => None,
        }
    }

    pub fn dict(&self, k: &str) -> Option<Dict> {
        match self.obj(k) {
            Some(Obj::Dict(d)) => Some(d),
            _ => None,
        }
    }

    pub fn color(&self, k: &str) -> Option<[f32; 3]> {
        color_of(&self.nums(k))
    }
}

/// An RGB colour of a colour array (gray, RGB, CMYK; empty: none).
pub(crate) fn color_of(v: &[f64]) -> Option<[f32; 3]> {
    let c = |x: f64| x.clamp(0.0, 1.0) as f32;
    match v.len() {
        1 => Some([c(v[0]); 3]),
        3 => Some([c(v[0]), c(v[1]), c(v[2])]),
        4 => {
            let k = 1.0 - v[3];
            Some([c((1.0 - v[0]) * k), c((1.0 - v[1]) * k), c((1.0 - v[2]) * k)])
        }
        _ => None,
    }
}

pub(crate) fn color_obj(c: Option<[f32; 3]>) -> Obj {
    match c {
        Some(c) => Obj::Array(c.iter().map(|&v| Obj::num((v as f64 * 1000.0).round() / 1000.0)).collect()),
        None => Obj::Array(Vec::new()),
    }
}

/// The rotation (degrees, counter-clockwise, user space) that shows text
/// upright on the page: the direction of user space that the page shows
/// to the right.
pub(crate) fn page_rotation(geo: &PageGeo) -> f64 {
    let inv = geo.to_page.inverse().as_coeffs();
    // Linear part applied to page (1, 0).
    let (x, y) = (inv[0], inv[1]);
    let deg = y.atan2(x).to_degrees();
    ((deg / 90.0).round() * 90.0).rem_euclid(360.0)
}

/// Parse a `/DA` string: font resource name, size, fill colour and stroke
/// colour (when it sets one).
pub(crate) fn parse_da(da: &str) -> (String, f64, Option<[f32; 3]>, Option<[f32; 3]>) {
    let mut font = String::from("Helv");
    let mut size = 0.0;
    let mut fill = None;
    let mut stroke = None;
    let mut stack: Vec<String> = Vec::new();
    for tok in da.split(|c: char| c.is_whitespace()).filter(|t| !t.is_empty()) {
        // A name glued to what comes before ("0 g/Helv").
        let parts: Vec<&str> = if let Some(i) = tok[1..].find('/').map(|i| i + 1) { vec![&tok[..i], &tok[i..]] } else { vec![tok] };
        for t in parts {
            let nums = |stack: &Vec<String>, n: usize| -> Option<Vec<f64>> {
                if stack.len() < n {
                    return None;
                }
                stack[stack.len() - n..].iter().map(|s| s.parse::<f64>().ok()).collect()
            };
            match t {
                "Tf" => {
                    if let Some(v) = nums(&stack, 1) {
                        size = v[0];
                    }
                    if stack.len() >= 2 {
                        font = stack[stack.len() - 2].trim_start_matches('/').to_string();
                    }
                }
                "g" => fill = nums(&stack, 1).and_then(|v| color_of(&v)),
                "rg" => fill = nums(&stack, 3).and_then(|v| color_of(&v)),
                "k" => fill = nums(&stack, 4).and_then(|v| color_of(&v)),
                "G" => stroke = nums(&stack, 1).and_then(|v| color_of(&v)),
                "RG" => stroke = nums(&stack, 3).and_then(|v| color_of(&v)),
                "K" => stroke = nums(&stack, 4).and_then(|v| color_of(&v)),
                _ => {
                    stack.push(t.to_string());
                    continue;
                }
            }
            stack.clear();
        }
    }
    (font, size, fill, stroke)
}

/// Styles from a `/DS` string (`font: bold italic 12pt Helvetica;
/// color:#FF0000; text-align:center`).
pub(crate) fn parse_ds(ds: &str, t: &mut TextStyle) {
    for decl in ds.split(';') {
        let Some((k, v)) = decl.split_once(':') else { continue };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "color" => {
                if let Some(c) = crate::draw::parse_css_color(v) {
                    t.color = c;
                }
            }
            "text-align" => {
                t.align = match v.to_ascii_lowercase().as_str() {
                    "center" => Align::Center,
                    "right" => Align::Right,
                    _ => Align::Left,
                }
            }
            "font-size" => {
                if let Ok(s) = v.trim_end_matches("pt").trim().parse::<f64>() {
                    t.size = s;
                }
            }
            "font-weight" => t.bold = v.contains("bold") || v.parse::<u32>().is_ok_and(|w| w >= 600),
            "font-style" => t.italic = v.contains("italic") || v.contains("oblique"),
            "font-family" => t.family = family_of(v),
            "font" => {
                for w in v.split_whitespace() {
                    let lw = w.to_ascii_lowercase();
                    if lw == "bold" {
                        t.bold = true;
                    } else if lw == "italic" || lw == "oblique" {
                        t.italic = true;
                    } else if let Ok(s) = lw.trim_end_matches("pt").parse::<f64>() {
                        t.size = s;
                    }
                }
                t.family = family_of(v);
            }
            _ => {}
        }
    }
}

fn family_of(v: &str) -> FontFamily {
    let l = v.to_ascii_lowercase();
    if l.contains("times") || l.contains("serif") && !l.contains("sans") {
        FontFamily::Times
    } else if l.contains("courier") || l.contains("mono") {
        FontFamily::Courier
    } else {
        FontFamily::Helvetica
    }
}

impl EditSession {
    /// Every annotation of `page` (not form fields and popups), with its
    /// properties, in drawing order. Annotations written directly into
    /// `/Annots` (not as objects) are left out.
    pub fn list_annotations(&self, page: usize) -> Vec<Annotation> {
        let mut out = Vec::new();
        for (index, entry) in self.page_annots(page).iter().enumerate() {
            let Some(id) = entry.as_ref_id() else { continue };
            if let Some(a) = self.read_annotation(page, index, id) {
                if !matches!(a.subtype, Subtype::Popup | Subtype::Widget) {
                    out.push(a);
                }
            }
        }
        out
    }

    /// Annotation `id` of `page`.
    pub fn annotation(&self, page: usize, id: Id) -> Option<Annotation> {
        let index = self.page_annots(page).iter().position(|a| a.as_ref_id() == Some(id))?;
        self.read_annotation(page, index, id)
    }

    /// The page an annotation is on (looked up through every page).
    pub fn page_of_annotation(&self, id: Id) -> Option<usize> {
        (0..self.page_count()).find(|&p| self.page_annots(p).iter().any(|a| a.as_ref_id() == Some(id)))
    }

    /// The topmost annotation under `p` (page space) that a user selects:
    /// not hidden, not a reply, not a form field or popup; links only with
    /// `links`. `tol` is the pick tolerance in points.
    pub fn hit_annotation(&self, page: usize, p: Point, tol: f64, links: bool) -> Option<(Annotation, HitPart)> {
        self.list_annotations(page)
            .into_iter()
            .rev()
            .filter(|a| !a.is_hidden() && !a.is_reply() && (links || a.subtype != Subtype::Link))
            .filter(|a| a.flags & crate::annot::flags::NO_VIEW as u32 == 0)
            .find_map(|a| a.hit(p, tol).map(|h| (a, h)))
    }

    pub(crate) fn read_annotation(&self, page: usize, index: usize, id: Id) -> Option<Annotation> {
        let geo = *self.pages.get(page)?;
        let d = self.get_dict(id)?;
        let r = Rd { s: self, d: &d };
        let subtype_name = r.name("Subtype").unwrap_or_default();
        let subtype = Subtype::from_name(&subtype_name);
        let flags = r.f("F").unwrap_or(0.0) as i64 as u32;
        let v = r.nums("Rect");
        if v.len() != 4 {
            return None;
        }
        let ru = Rect::new(v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3]));
        let unit = geo.unit;
        let rect = if flags & crate::annot::flags::NO_ROTATE as u32 != 0 {
            let c = geo.to_page * Point::new(ru.x0, ru.y1);
            Rect::new(c.x, c.y, c.x + ru.width() * unit, c.y + ru.height() * unit)
        } else {
            geo.user_rect_to_page([ru.x0, ru.y0, ru.x1, ru.y1])
        };
        let pts = |v: &[f64]| -> Vec<Point> { v.chunks_exact(2).map(|c| geo.to_page * Point::new(c[0], c[1])).collect() };
        // Border.
        let mut border = Border::default();
        if let Some(bs) = r.dict("BS") {
            let br = Rd { s: self, d: &bs };
            border.width = br.f("W").unwrap_or(1.0) * unit;
            border.style = BorderStyle::from_code(br.name("S").unwrap_or_default().as_bytes());
            let dash = br.nums("D");
            if !dash.is_empty() {
                border.dash = dash.iter().map(|v| v * unit).collect();
            }
        } else {
            let b = r.nums("Border");
            if b.len() >= 3 {
                border.width = b[2] * unit;
            }
            if let Some(Obj::Array(a)) = r.obj("Border") {
                if let Some(Obj::Array(dash)) = a.get(3) {
                    let dash: Vec<f64> = dash.iter().filter_map(|x| x.as_f64()).map(|v| v * unit).collect();
                    if !dash.is_empty() {
                        border.style = BorderStyle::Dashed;
                        border.dash = dash;
                    }
                }
            }
        }
        if let Some(be) = r.dict("BE") {
            let br = Rd { s: self, d: &be };
            if br.name("S").as_deref() == Some("C") {
                border.cloudy = Some(br.f("I").unwrap_or(0.0));
            }
        }
        let rd = {
            let v = r.nums("RD");
            if v.len() == 4 {
                [v[0].max(0.0), v[1].max(0.0), v[2].max(0.0), v[3].max(0.0)]
            } else {
                [0.0; 4]
            }
        };
        let inner_user = Rect::new(ru.x0 + rd[0], ru.y0 + rd[1], (ru.x1 - rd[2]).max(ru.x0 + rd[0]), (ru.y1 - rd[3]).max(ru.y0 + rd[1]));
        let le = match r.obj("LE") {
            Some(Obj::Array(a)) => {
                let n: Vec<LineEnding> = a.iter().map(|x| if let Obj::Name(n) = x { LineEnding::from_name(n) } else { LineEnding::None }).collect();
                [n.first().copied().unwrap_or_default(), n.get(1).copied().unwrap_or_default()]
            }
            Some(Obj::Name(n)) => [LineEnding::from_name(&n), LineEnding::None],
            _ => [LineEnding::None; 2],
        };
        let mut rotation = 0.0;
        let mut callout = Vec::new();
        let mut interior = r.color("IC");
        let mut color = r.color("C");
        let mut text = None;
        let shape = match subtype {
            Subtype::Highlight | Subtype::Underline | Subtype::Squiggly | Subtype::StrikeOut | Subtype::Redact | Subtype::Link
                if r.nums("QuadPoints").len() >= 8 =>
            {
                let q = r.nums("QuadPoints");
                Shape::Quads(
                    q.chunks_exact(8)
                        .map(|c| {
                            let p = |i: usize| geo.to_page * Point::new(c[i], c[i + 1]);
                            [p(0), p(2), p(4), p(6)]
                        })
                        .collect(),
                )
            }
            Subtype::Line => {
                let l = r.nums("L");
                if l.len() == 4 {
                    Shape::Line { start: geo.to_page * Point::new(l[0], l[1]), end: geo.to_page * Point::new(l[2], l[3]) }
                } else {
                    Shape::Rect
                }
            }
            Subtype::Polygon | Subtype::PolyLine => {
                let v = r.nums("Vertices");
                if v.len() >= 4 {
                    Shape::Path { points: pts(&v), closed: subtype == Subtype::Polygon }
                } else {
                    Shape::Rect
                }
            }
            Subtype::Ink => match r.obj("InkList") {
                Some(Obj::Array(a)) => Shape::Ink(
                    a.iter()
                        .filter_map(|s| match self.resolve(s) {
                            Some(Obj::Array(v)) => Some(pts(&v.iter().filter_map(|x| x.as_f64()).collect::<Vec<_>>())),
                            _ => None,
                        })
                        .filter(|s: &Vec<Point>| !s.is_empty())
                        .collect(),
                ),
                _ => Shape::Rect,
            },
            Subtype::Square | Subtype::Circle => {
                // The border's centre line: the rectangle less /RD; a cloud
                // goes through it, a plain border is inside it.
                let c = if border.cloudy.is_some() {
                    inner_user
                } else {
                    let h = (border.width / unit * 0.5).min(inner_user.width() * 0.5).min(inner_user.height() * 0.5);
                    inner_user.inflate(-h, -h)
                };
                Shape::Box { inner: geo.user_rect_to_page([c.x0, c.y0, c.x1, c.y1]) }
            }
            Subtype::Caret | Subtype::Redact | Subtype::Link => Shape::Box { inner: geo.user_rect_to_page([inner_user.x0, inner_user.y0, inner_user.x1, inner_user.y1]) },
            Subtype::FreeText | Subtype::Stamp => {
                let cl = if subtype == Subtype::FreeText { r.nums("CL") } else { Vec::new() };
                if cl.len() >= 4 {
                    callout = pts(&cl);
                }
                let total = r.f("Rotate").unwrap_or(0.0).rem_euclid(360.0);
                let prot = page_rotation(&geo);
                rotation = (total - prot).rem_euclid(360.0);
                let (center, dims) = self.box_of(&d, ru, if subtype == Subtype::FreeText { inner_user } else { ru }, total, !callout.is_empty());
                let c = geo.to_page * center;
                let (w, h) = (dims.0 * unit, dims.1 * unit);
                if subtype == Subtype::FreeText {
                    let mut t = TextStyle::default();
                    let da = r.text("DA").unwrap_or_default();
                    let (font, size, fill, stroke) = parse_da(&da);
                    if let Some(s) = crate::font::StdFont::of(&font) {
                        t.family = match s.family {
                            crate::font::Family::Helvetica => FontFamily::Helvetica,
                            crate::font::Family::Times => FontFamily::Times,
                            crate::font::Family::Courier => FontFamily::Courier,
                        };
                        t.bold = s.bold;
                        t.italic = s.italic;
                    }
                    if size > 0.0 {
                        t.size = size * unit;
                    }
                    if let Some(f) = fill {
                        t.color = f;
                    }
                    if let Some(ds) = r.text("DS") {
                        let before = t.size;
                        parse_ds(&ds, &mut t);
                        if t.size != before {
                            t.size *= unit;
                        }
                    }
                    t.align = Align::from_q(r.f("Q").unwrap_or(0.0) as i64);
                    text = Some(t);
                    // /C is the background; the border has the colour of
                    // the text unless the /DA strokes in another.
                    interior = color;
                    color = Some(stroke.unwrap_or(t.color));
                }
                Shape::Box { inner: Rect::new(c.x - w * 0.5, c.y - h * 0.5, c.x + w * 0.5, c.y + h * 0.5) }
            }
            _ => Shape::Rect,
        };
        let irt = d.get("IRT").and_then(Obj::as_ref_id);
        let popup = d.get("Popup").and_then(Obj::as_ref_id);
        let measure = crate::shapes::read_measure(&r, unit);
        let redact = (subtype == Subtype::Redact).then(|| crate::redact::read_style(&r, unit));
        let (link, link_style) = if subtype == Subtype::Link {
            (crate::link::read_target(self, &r), Some(crate::link::read_style(&r, &border)))
        } else {
            (None, None)
        };
        let stamp = (subtype == Subtype::Stamp).then(|| crate::stamp::read_look(&r)).flatten();
        let cap = r.obj("Cap") == Some(Obj::Bool(true));
        let regenerable = match subtype {
            Subtype::Highlight
            | Subtype::Underline
            | Subtype::Squiggly
            | Subtype::StrikeOut
            | Subtype::Caret
            | Subtype::Line
            | Subtype::Square
            | Subtype::Circle
            | Subtype::Polygon
            | Subtype::PolyLine
            | Subtype::Ink
            | Subtype::FreeText
            | Subtype::Redact
            | Subtype::Link => !matches!(shape, Shape::Rect),
            Subtype::Text => irt.is_none(),
            Subtype::Stamp => true,
            _ => false,
        };
        let leader = Leader {
            length: r.f("LL").unwrap_or(0.0) * unit,
            extension: r.f("LLE").unwrap_or(0.0).abs() * unit,
            offset: r.f("LLO").unwrap_or(0.0).abs() * unit,
        };
        let opacity = r.f("CA").unwrap_or(1.0).clamp(0.0, 1.0) as f32;
        Some(Annotation {
            id,
            page,
            index,
            subtype,
            subtype_name,
            intent: r.name("IT"),
            rect,
            shape,
            callout,
            rotation,
            color,
            interior,
            opacity,
            border,
            endings: le,
            leader,
            caption: cap,
            caption_top: r.name("CP").as_deref() == Some("Top"),
            text,
            author: r.text("T").unwrap_or_default(),
            subject: r.text("Subj").unwrap_or_default(),
            contents: r.text("Contents").unwrap_or_default(),
            rich_text: r.text("RC"),
            name: r.text("NM").unwrap_or_default(),
            modified: r.text("M").unwrap_or_default(),
            created: r.text("CreationDate").unwrap_or_default(),
            flags,
            icon: r.name("Name"),
            in_reply_to: irt,
            reply_type: irt.map(|_| r.name("RT").unwrap_or_else(|| "R".into())),
            state_model: r.text("StateModel").or_else(|| r.name("StateModel")),
            state: r.text("State").or_else(|| r.name("State")),
            popup,
            measure,
            redact,
            link,
            link_style,
            stamp,
            regenerable,
        })
    }

    /// The box of a free text or stamp in user space: its centre and its
    /// size along the text (before turning). From the appearance's
    /// `/BBox` and `/Matrix` when it is turned (as made here and by
    /// Acrobat), else the rectangle (less `/RD`), sides swapped for a
    /// quarter turn.
    fn box_of(&self, d: &Dict, rect: Rect, inner: Rect, total: f64, callout: bool) -> (Point, (f64, f64)) {
        let quarter = (total / 90.0).round() as i64;
        let multiple = (total - quarter as f64 * 90.0).abs() < 0.01;
        if !callout && total != 0.0 {
            if let Some((bbox, m)) = self.ap_frame(d) {
                let tb = m.transform_rect_bbox(bbox);
                if tb.width() > 1e-6 && tb.height() > 1e-6 {
                    let s = (rect.width() / tb.width() + rect.height() / tb.height()) * 0.5;
                    return (rect.center(), (bbox.width() * s, bbox.height() * s));
                }
            }
        }
        let c = if callout { inner.center() } else { rect.center() };
        let b = if callout { inner } else { rect };
        if multiple && quarter.rem_euclid(2) == 1 {
            (c, (b.height(), b.width()))
        } else {
            (c, (b.width(), b.height()))
        }
    }

    /// The `/BBox` and `/Matrix` of an annotation's normal appearance.
    pub(crate) fn ap_frame(&self, d: &Dict) -> Option<(Rect, Affine)> {
        let ap = match d.get("AP").and_then(|a| self.resolve(a)) {
            Some(Obj::Dict(ap)) => ap,
            _ => return None,
        };
        let n = ap.get("N")?.as_ref_id()?;
        let sd = self.ap_stream_dict(n)?;
        let r = Rd { s: self, d: &sd };
        let b = r.nums("BBox");
        if b.len() != 4 {
            return None;
        }
        let m = r.nums("Matrix");
        let m = if m.len() == 6 { Affine::new([m[0], m[1], m[2], m[3], m[4], m[5]]) } else { Affine::IDENTITY };
        Some((Rect::new(b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3])), m))
    }

    // ----------------------------------------------------------- editing

    /// Change annotation `id` of `page` (see [`AnnotEdit`]); its
    /// appearance is drawn again when this crate knows how to draw it,
    /// otherwise it is kept and fitted to the new rectangle. A locked
    /// annotation only takes text and flag changes.
    pub fn edit_annotation(&mut self, page: usize, id: Id, edit: &AnnotEdit) -> Result<(), String> {
        self.edit_annotation_one(page, id, edit)
    }

    /// [`EditSession::edit_annotation`]; with `force` a locked annotation
    /// takes any change (moving, resizing, restyling).
    pub fn edit_annotation_checked(&mut self, page: usize, id: Id, edit: &AnnotEdit, force: bool) -> Result<(), String> {
        if !force {
            return self.edit_annotation_one(page, id, edit);
        }
        self.edit_annotation_many_checked(page, id, std::slice::from_ref(edit), true)
    }

    /// [`EditSession::edit_annotation_many`]; with `force` a locked
    /// annotation takes any change.
    pub fn edit_annotation_many_checked(&mut self, page: usize, id: Id, edits: &[AnnotEdit], force: bool) -> Result<(), String> {
        if !force {
            return self.edit_annotation_many(page, id, edits);
        }
        self.check_annotate()?;
        let old = self.annotation(page, id).ok_or("the annotation is missing")?;
        let mut a = old.clone();
        for e in edits {
            a.apply(e)?;
        }
        if a == old {
            return Ok(());
        }
        self.store_annotation(&old, &a)
    }

    fn edit_annotation_one(&mut self, page: usize, id: Id, edit: &AnnotEdit) -> Result<(), String> {
        self.check_annotate()?;
        let old = self.annotation(page, id).ok_or("the annotation is missing")?;
        if old.is_locked() && !edit.allowed_when_locked() {
            return Err("the annotation is locked".into());
        }
        let mut a = old.clone();
        a.apply(edit)?;
        if a == old {
            return Ok(());
        }
        self.store_annotation(&old, &a)
    }

    /// Several changes as one (each applied in turn, the appearance drawn
    /// once).
    pub fn edit_annotation_many(&mut self, page: usize, id: Id, edits: &[AnnotEdit]) -> Result<(), String> {
        self.check_annotate()?;
        let old = self.annotation(page, id).ok_or("the annotation is missing")?;
        let mut a = old.clone();
        for e in edits {
            if old.is_locked() && !e.allowed_when_locked() {
                return Err("the annotation is locked".into());
            }
            a.apply(e)?;
        }
        if a == old {
            return Ok(());
        }
        self.store_annotation(&old, &a)
    }

    /// Write `a` (changed from `old`) back: the entries that changed, the
    /// geometry, a new appearance.
    pub(crate) fn store_annotation(&mut self, old: &Annotation, a: &Annotation) -> Result<(), String> {
        let measured;
        let a = if a.measure.is_some() {
            measured = crate::shapes::remeasure(a);
            &measured
        } else {
            a
        };
        let geo = *self.page_count_check(a.page)?;
        let mut d = self.get_dict(a.id).ok_or("the annotation is missing")?;
        let unit = geo.unit;
        let u = |p: Point| geo.to_user(p);
        let flat = |v: &[Point]| Obj::nums(&v.iter().map(|&p| u(p)).flat_map(|p| [p.x, p.y]).collect::<Vec<_>>());
        if a.color != old.color && a.subtype != Subtype::FreeText {
            d.set("C", color_obj(a.color));
        }
        if a.interior != old.interior {
            if a.subtype == Subtype::FreeText {
                d.set("C", color_obj(a.interior));
            } else if a.interior.is_some() {
                d.set("IC", color_obj(a.interior));
            } else {
                d.remove("IC");
            }
        }
        if a.opacity != old.opacity {
            d.set("CA", Obj::num((a.opacity as f64 * 1000.0).round() / 1000.0));
        }
        if a.border != old.border {
            write_border(&mut d, &a.border, unit);
        }
        if a.endings != old.endings {
            d.set("LE", Obj::Array(a.endings.iter().map(|e| Obj::name(e.name())).collect()));
        }
        if a.leader != old.leader {
            d.set("LL", Obj::num(a.leader.length / unit));
            d.set("LLE", Obj::num(a.leader.extension / unit));
            d.set("LLO", Obj::num(a.leader.offset / unit));
        }
        if a.caption != old.caption || a.caption_top != old.caption_top {
            d.set("Cap", Obj::Bool(a.caption));
            d.set("CP", Obj::name(if a.caption_top { "Top" } else { "Inline" }));
        }
        let text_changed = |x: &str, y: &str| x != y;
        if text_changed(&a.author, &old.author) {
            d.set("T", Obj::text(&a.author));
        }
        if text_changed(&a.subject, &old.subject) {
            d.set("Subj", Obj::text(&a.subject));
        }
        if text_changed(&a.contents, &old.contents) {
            d.set("Contents", Obj::text(&a.contents));
        }
        if a.rich_text != old.rich_text {
            match &a.rich_text {
                Some(rc) => d.set("RC", Obj::text(rc)),
                None => {
                    d.remove("RC");
                }
            }
        }
        if a.flags != old.flags {
            d.set("F", Obj::Int(a.flags as i64));
        }
        if a.icon != old.icon {
            if let Some(n) = &a.icon {
                d.set("Name", Obj::name(n));
            }
        }
        if a.measure != old.measure {
            crate::shapes::write_measure(&mut d, a, unit);
        }
        if a.link != old.link || a.link_style != old.link_style {
            crate::link::write_link(self, &mut d, a)?;
        }
        if a.redact != old.redact {
            crate::redact::write_style(&mut d, a, unit);
        }
        if a.callout != old.callout {
            d.set("CL", flat(&a.callout));
        }
        if a.shape != old.shape || a.rect != old.rect {
            match &a.shape {
                Shape::Quads(q) => {
                    d.set("QuadPoints", Obj::nums(&q.iter().flatten().map(|&p| u(p)).flat_map(|p| [p.x, p.y]).collect::<Vec<_>>()))
                }
                Shape::Line { start, end } => d.set("L", flat(&[*start, *end])),
                Shape::Path { points, .. } => d.set("Vertices", flat(points)),
                Shape::Ink(s) => d.set("InkList", Obj::Array(s.iter().map(|s| flat(s)).collect())),
                Shape::Box { .. } | Shape::Rect => {}
            }
        }
        if a.subtype == Subtype::FreeText
            && (a.rich_text.is_none() || a.text != old.text || a.contents != old.contents || a.color != old.color || a.interior != old.interior)
        {
            // /DA, /DS and the rich text are made from the text and its
            // style, so that readers that show /RC show the same.
            crate::freetext::write_text_entries(&mut d, a, unit);
        }
        d.set("M", Obj::text(&pdf_date_now()));
        let page = a.page;
        let regenerate = a.regenerable && (a.subtype != Subtype::Stamp || a.stamp.is_some());
        if regenerate {
            let built = self.build_appearance(a, &geo)?;
            self.set_appearance(&mut d, built);
        } else if a.rotation != old.rotation || a.opacity != old.opacity {
            // Keep the appearance, wrapped in a form that turns it or
            // gives it the new opacity.
            match self.wrap_appearance(&d, a, &geo) {
                Some(b) => self.set_appearance(&mut d, b),
                None => d.set("Rect", rect_user_obj(&geo, a)),
            }
        } else if a.shape != old.shape || a.rect != old.rect {
            // A new /Rect: the appearance is fitted to it.
            match self.wrap_appearance(&d, a, &geo).filter(|_| a.rotation != 0.0) {
                Some(b) => self.set_appearance(&mut d, b),
                None => d.set("Rect", rect_user_obj(&geo, a)),
            }
        }
        self.put(a.id, Obj::Dict(d));
        self.touch(page);
        Ok(())
    }

    /// Set the annotation's `/AP` (and `/Rect`, `/RD`, extras) from a
    /// built appearance; the previous appearance, if this session made
    /// it, is forgotten.
    pub(crate) fn set_appearance(&mut self, d: &mut Dict, b: Built) {
        let old_ap: Vec<Id> = match d.get("AP").and_then(|a| self.resolve(a)) {
            Some(Obj::Dict(ap)) => {
                let mut v = Vec::new();
                crate::session::refs_of(&Obj::Dict(ap), &mut v);
                v
            }
            _ => Vec::new(),
        };
        let mut resources = b.resources;
        let mut content = b.content;
        if b.opacity < 1.0 || b.multiply {
            let mut gs = Dict::new().with("Type", Obj::name("ExtGState"));
            if b.opacity < 1.0 {
                let o = Obj::num((b.opacity as f64 * 1000.0).round() / 1000.0);
                gs.set("CA", o.clone());
                gs.set("ca", o);
            }
            if b.multiply {
                gs.set("BM", Obj::name("Multiply"));
            }
            let mut ext = match resources.remove("ExtGState") {
                Some(Obj::Dict(e)) => e,
                _ => Dict::new(),
            };
            ext.set("GSa", Obj::Dict(gs));
            resources.set("ExtGState", Obj::Dict(ext));
            content = format!("/GSa gs\n{content}");
        }
        let mut sd = Dict::new()
            .with("Type", Obj::name("XObject"))
            .with("Subtype", Obj::name("Form"))
            .with("FormType", Obj::Int(1))
            .with("BBox", Obj::nums(&[b.bbox.x0, b.bbox.y0, b.bbox.x1, b.bbox.y1]))
            .with("Resources", Obj::Dict(resources));
        if let Some(m) = b.matrix {
            sd.set("Matrix", Obj::nums(&m.as_coeffs().map(|v| (v * 1e6).round() / 1e6)));
        }
        for (k, v) in b.form_extra {
            sd.set(&k, v);
        }
        let ap = crate::font::flate_stream(sd, content.as_bytes());
        let ap_id = self.add(ap);
        let mut apd = Dict::new().with("N", Obj::reference(ap_id));
        for (k, v) in b.ap_extra {
            apd.set(&k, v);
        }
        d.set("AP", Obj::Dict(apd));
        d.set("Rect", Obj::nums(&[b.rect.x0, b.rect.y0, b.rect.x1, b.rect.y1].map(|v| (v * 1e4).round() / 1e4)));
        match b.rd {
            Some(rd) => d.set("RD", Obj::nums(&rd.map(|v| (v * 1e4).round() / 1e4))),
            None => {
                d.remove("RD");
            }
        }
        for (k, v) in b.extra {
            d.set(&k, v);
        }
        d.remove("AS");
        let mut keep = b.keep;
        keep.push(ap_id);
        self.drop_replaced(&old_ap, &keep);
    }

    /// Draw the appearance of `a` (a type this crate draws).
    pub(crate) fn build_appearance(&mut self, a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
        match a.subtype {
            Subtype::Highlight | Subtype::Underline | Subtype::Squiggly | Subtype::StrikeOut => crate::shapes::ap_text_markup(a, geo),
            Subtype::Caret => crate::shapes::ap_caret(a, geo),
            Subtype::Line => crate::shapes::ap_line(self, a, geo),
            Subtype::Square | Subtype::Circle => crate::shapes::ap_square_circle(a, geo),
            Subtype::Polygon | Subtype::PolyLine => crate::shapes::ap_poly(self, a, geo),
            Subtype::Ink => crate::shapes::ap_ink(a, geo),
            Subtype::Text => crate::comments::ap_note(a, geo),
            Subtype::FreeText => crate::freetext::ap_free_text(self, a, geo),
            Subtype::Stamp => crate::stamp::ap_vector_stamp(self, a, geo),
            Subtype::Redact => crate::redact::ap_redact(self, a, geo),
            Subtype::Link => crate::link::ap_link(a, geo),
            _ => Err("this annotation type is not drawn here".into()),
        }
    }

    /// An appearance that draws the annotation's current one fitted to the
    /// (turned) box and with the opacity of `a`.
    fn wrap_appearance(&mut self, d: &Dict, a: &Annotation, geo: &PageGeo) -> Option<Built> {
        let ap = match d.get("AP").and_then(|x| self.resolve(x)) {
            Some(Obj::Dict(ap)) => ap,
            _ => return None,
        };
        let mut inner_id = ap.get("N")?.as_ref_id()?;
        // A wrapper made here before: wrap what it wraps.
        if let Some(sd) = self.ap_stream_dict(inner_id) {
            if sd.get("PdfrustWrap").is_some() {
                if let Some(Obj::Dict(res)) = sd.get("Resources").and_then(|r| self.resolve(r)) {
                    if let Some(Obj::Dict(x)) = res.get("XObject").and_then(|r| self.resolve(r)) {
                        if let Some(i) = x.get("X0").and_then(Obj::as_ref_id) {
                            inner_id = i;
                        }
                    }
                }
            }
        }
        let sd = self.ap_stream_dict(inner_id)?;
        let r = Rd { s: self, d: &sd };
        let b = r.nums("BBox");
        if b.len() != 4 {
            return None;
        }
        let bbox = Rect::new(b[0].min(b[2]), b[1].min(b[3]), b[0].max(b[2]), b[1].max(b[3]));
        let m = r.nums("Matrix");
        let m = if m.len() == 6 { Affine::new([m[0], m[1], m[2], m[3], m[4], m[5]]) } else { Affine::IDENTITY };
        let tb = m.transform_rect_bbox(bbox);
        if tb.width() <= 0.0 || tb.height() <= 0.0 {
            return None;
        }
        let (local_w, local_h, matrix, rect) = match &a.shape {
            Shape::Box { inner } => {
                let total = (page_rotation(geo) + a.rotation).rem_euclid(360.0);
                let (w, h) = (inner.width() / geo.unit, inner.height() / geo.unit);
                let c = geo.to_user(inner.center());
                let rot = Affine::rotate(total.to_radians());
                let rb = rot.transform_rect_bbox(Rect::new(0.0, 0.0, w, h));
                (w, h, Some(rot), Rect::new(c.x - rb.width() * 0.5, c.y - rb.height() * 0.5, c.x + rb.width() * 0.5, c.y + rb.height() * 0.5))
            }
            _ => {
                let ru = rect_user(geo, a);
                (ru.width(), ru.height(), None, ru)
            }
        };
        let fit = Affine::new([local_w / tb.width(), 0.0, 0.0, local_h / tb.height(), -tb.x0 * local_w / tb.width(), -tb.y0 * local_h / tb.height()]);
        let mut p = crate::draw::Pen::new();
        p.save().cm(fit * m).raw("/X0 Do\n").restore();
        let resources = Dict::new().with("XObject", Obj::Dict(Dict::new().with("X0", Obj::reference(inner_id))));
        Some(Built {
            content: p.s,
            bbox: Rect::new(0.0, 0.0, local_w, local_h),
            matrix,
            resources,
            rect,
            rd: None,
            multiply: false,
            opacity: a.opacity,
            extra: if a.subtype == Subtype::Stamp || a.subtype == Subtype::FreeText {
                vec![("Rotate".into(), Obj::num((page_rotation(geo) + a.rotation).rem_euclid(360.0).round()))]
            } else {
                Vec::new()
            },
            ap_extra: Vec::new(),
            form_extra: vec![("PdfrustWrap".into(), Obj::Bool(true))],
            keep: vec![inner_id],
        })
    }

    /// Change the order of annotation `id` in the page's `/Annots` (its
    /// popup moves with it).
    pub fn reorder_annotation(&mut self, page: usize, id: Id, order: Order) -> Result<(), String> {
        self.check_annotate()?;
        let mut annots = self.page_annots(page);
        let i = annots.iter().position(|a| a.as_ref_id() == Some(id)).ok_or("the annotation is missing")?;
        let popup = self.get_dict(id).and_then(|d| d.get("Popup").and_then(Obj::as_ref_id));
        let entry = annots.remove(i);
        let mut old_pos = i;
        let pop_entry = popup.and_then(|p| annots.iter().position(|a| a.as_ref_id() == Some(p))).map(|j| {
            if j < old_pos {
                old_pos -= 1;
            }
            annots.remove(j)
        });
        // Positions among the other annotations (popups stay after theirs).
        let is_popup = |s: &EditSession, o: &Obj| o.as_ref_id().and_then(|i| s.get_dict(i)).is_some_and(|d| d.name("Subtype") == Some(b"Popup"));
        let others: Vec<usize> = (0..annots.len()).filter(|&j| !is_popup(self, &annots[j])).collect();
        let n = others.len();
        let rank = others.iter().filter(|&&j| j < old_pos).count();
        let new_rank = match order {
            Order::Front => n,
            Order::Back => 0,
            Order::Forward => (rank + 1).min(n),
            Order::Backward => rank.saturating_sub(1),
        };
        let at = if new_rank < n { others[new_rank] } else { annots.len() };
        annots.insert(at, entry);
        if let Some(p) = pop_entry {
            annots.insert(at + 1, p);
        }
        self.set_page_annots(page, annots);
        Ok(())
    }

    /// A copy of annotation `id` moved by `offset` (page space) on the same
    /// page, with a new name and its own popup.
    pub fn duplicate_annotation(&mut self, page: usize, id: Id, offset: Vec2) -> Result<Id, String> {
        self.check_annotate()?;
        let blob = self.copy_annotation(page, id)?;
        let a = self.annotation(page, id).ok_or("the annotation is missing")?;
        let target = a.geometry_bounds().center() + offset;
        self.paste_annotation(page, &blob, Some(target))
    }
}

/// `/Rect` in user space of an annotation (from its page-space rect).
pub(crate) fn rect_user(geo: &PageGeo, a: &Annotation) -> Rect {
    if a.flags & crate::annot::flags::NO_ROTATE as u32 != 0 {
        let c = geo.to_user(Point::new(a.rect.x0, a.rect.y0));
        let (w, h) = (a.rect.width() / geo.unit, a.rect.height() / geo.unit);
        Rect::new(c.x, c.y - h, c.x + w, c.y)
    } else {
        geo.to_page.inverse().transform_rect_bbox(a.rect)
    }
}

fn rect_user_obj(geo: &PageGeo, a: &Annotation) -> Obj {
    let r = rect_user(geo, a);
    Obj::nums(&[r.x0, r.y0, r.x1, r.y1].map(|v| (v * 1e4).round() / 1e4))
}

/// Write `/BS` (and `/BE`) for a border; `/Border` is removed (`/BS`
/// takes precedence and they must not disagree).
pub(crate) fn write_border(d: &mut Dict, b: &Border, unit: f64) {
    let mut bs = Dict::new().with("Type", Obj::name("Border")).with("W", Obj::num((b.width / unit * 1e4).round() / 1e4)).with("S", Obj::name(b.style.code()));
    if b.style == BorderStyle::Dashed {
        bs.set("D", Obj::nums(&b.dash.iter().map(|v| v / unit).collect::<Vec<_>>()));
    }
    d.set("BS", Obj::Dict(bs));
    d.remove("Border");
    match b.cloudy {
        Some(i) => d.set("BE", Obj::Dict(Dict::new().with("S", Obj::name("C")).with("I", Obj::num(i.clamp(0.0, 2.0))))),
        None => {
            d.remove("BE");
        }
    }
}

/// A drawn appearance, ready to be written ([`EditSession::set_appearance`]).
pub(crate) struct Built {
    pub content: String,
    pub bbox: Rect,
    pub matrix: Option<Affine>,
    pub resources: Dict,
    /// The annotation's `/Rect`, user space.
    pub rect: Rect,
    pub rd: Option<[f64; 4]>,
    pub multiply: bool,
    pub opacity: f32,
    /// More entries of the annotation dictionary (e.g. `/Rotate`).
    pub extra: Vec<(String, Obj)>,
    /// More entries of `/AP` (e.g. `/D`).
    pub ap_extra: Vec<(String, Obj)>,
    /// More entries of the form's dictionary.
    pub form_extra: Vec<(String, Obj)>,
    /// Objects of the previous appearance still used.
    pub keep: Vec<Id>,
}

impl Built {
    pub fn new(content: String, bbox: Rect, rect: Rect, opacity: f32) -> Built {
        Built {
            content,
            bbox,
            matrix: None,
            resources: Dict::new(),
            rect,
            rd: None,
            multiply: false,
            opacity,
            extra: Vec::new(),
            ap_extra: Vec::new(),
            form_extra: Vec::new(),
            keep: Vec::new(),
        }
    }
}

/// One change of the annotation tools, as a value: run again in order on a
/// session made from the file, the same steps give the same objects (the
/// application's undo replays them).
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotOp {
    Edit { page: usize, id: Id, edits: Vec<AnnotEdit> },
    Delete { page: usize, id: Id },
    Duplicate { page: usize, id: Id, offset: Vec2 },
    /// Paste a clipboard blob ([`EditSession::copy_annotation`]); `at`
    /// is the centre on the page (page space), `None`: where it was.
    Paste { page: usize, blob: Arc<Vec<u8>>, at: Option<Point> },
    Reorder { page: usize, id: Id, order: Order },
    Shape(crate::shapes::ShapeSpec),
    Caret { page: usize, spec: crate::shapes::CaretSpec },
    Replace { page: usize, strike: Vec<Rect>, caret: crate::shapes::CaretSpec },
    Squiggly { page: usize, rects: Vec<Rect>, color: [f32; 3] },
    FreeText(crate::freetext::FreeTextSpec),
    Stamp(crate::stamp::StampSpec),
    Image { page: usize, rect: Rect, image: Arc<Vec<u8>>, name: Option<String> },
    PdfStamp { page: usize, rect: Rect, pdf: Arc<Vec<u8>> },
    Signature { page: usize, rect: Rect, signature: crate::stamp::SignatureBlob, color: [f32; 3] },
    Popup { page: usize, id: Id },
    Comment { page: usize, id: Id, text: String },
    Reply { page: usize, parent: Id, text: String },
    State { page: usize, parent: Id, model: crate::comments::StateModel, state: String },
    Redact { page: usize, quads: Vec<[Point; 4]>, style: RedactStyle },
    Link { page: usize, rect: Rect, target: LinkTarget, style: LinkStyle },
}

impl AnnotOp {
    /// Make the change in `s`; the new annotation's id for those that add one.
    pub fn run(&self, s: &mut EditSession) -> Result<Option<Id>, String> {
        match self {
            AnnotOp::Edit { page, id, edits } => s.edit_annotation_many(*page, *id, edits).map(|_| None),
            AnnotOp::Delete { page, id } => s.delete_annotation(*page, *id).then_some(None).ok_or_else(|| "nothing selected".into()),
            AnnotOp::Duplicate { page, id, offset } => s.duplicate_annotation(*page, *id, *offset).map(Some),
            AnnotOp::Paste { page, blob, at } => s.paste_annotation(*page, blob, *at).map(Some),
            AnnotOp::Reorder { page, id, order } => s.reorder_annotation(*page, *id, *order).map(|_| None),
            AnnotOp::Shape(spec) => s.add_shape(spec).map(Some),
            AnnotOp::Caret { page, spec } => s.add_caret(*page, spec).map(Some),
            AnnotOp::Replace { page, strike, caret } => s.add_replacement(*page, strike, caret).map(|(c, _)| Some(c)),
            AnnotOp::Squiggly { page, rects, color } => s.add_squiggly(*page, rects, *color).map(Some),
            AnnotOp::FreeText(spec) => s.add_free_text(spec).map(Some),
            AnnotOp::Stamp(spec) => s.add_stamp(spec).map(Some),
            AnnotOp::Image { page, rect, image, name } => s.add_image_stamp(*page, *rect, image, name.as_deref()).map(Some),
            AnnotOp::PdfStamp { page, rect, pdf } => s.add_pdf_stamp(*page, *rect, pdf).map(Some),
            AnnotOp::Signature { page, rect, signature, color } => s.add_signature(*page, *rect, signature, *color).map(Some),
            AnnotOp::Popup { page, id } => s.ensure_popup(*page, *id).map(Some),
            AnnotOp::Comment { page, id, text } => s.set_comment(*page, *id, text).map(|_| None),
            AnnotOp::Reply { page, parent, text } => s.add_reply(*page, *parent, text).map(Some),
            AnnotOp::State { page, parent, model, state } => s.set_review_state(*page, *parent, *model, state).map(Some),
            AnnotOp::Redact { page, quads, style } => s.add_redaction(*page, quads, style).map(Some),
            AnnotOp::Link { page, rect, target, style } => s.add_link(*page, *rect, target, style).map(Some),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn da_strings() {
        let (f, s, fill, stroke) = parse_da("/Helv 12 Tf 0 0 1 rg 1 0 0 RG");
        assert_eq!((f.as_str(), s), ("Helv", 12.0));
        assert_eq!(fill, Some([0.0, 0.0, 1.0]));
        assert_eq!(stroke, Some([1.0, 0.0, 0.0]));
        let (f, s, fill, _) = parse_da("0 g/TiBo 9.5 Tf");
        assert_eq!((f.as_str(), s, fill), ("TiBo", 9.5, Some([0.0; 3])));
    }

    #[test]
    fn ds_strings() {
        let mut t = TextStyle::default();
        parse_ds("font: bold italic 14pt Times New Roman; text-align:center; color:#FF0000", &mut t);
        assert!(t.bold && t.italic);
        assert_eq!(t.size, 14.0);
        assert_eq!(t.family, FontFamily::Times);
        assert_eq!(t.align, Align::Center);
        assert_eq!(t.color, [1.0, 0.0, 0.0]);
    }
}
