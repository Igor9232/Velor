//! The annotation tools' logic, free of egui and of the application: what
//! a tool takes from the pointer, what Shift constrains, the gestures of
//! drawing and of direct manipulation (move, resize, turn, marquee), the
//! outlines shown while they last, and the operations they end in
//! (`pdfrust_annot::AnnotOp`). Everything is in page space (points,
//! `/UserUnit` applied, y down); the application (`edit_app.rs`) converts
//! the pointer and draws the previews. Unit tested.

use pdfrust_annot::{
    AnnotEdit, AnnotOp, Annotation, CaretSpec, FreeTextSpec, Handle, Id, LineEnding, LinkStyle, MeasureScale, RedactStyle, Shape, ShapeSpec,
    Subtype,
};
use pdfrust_core::kurbo::{Affine, Point, Rect, Vec2};

use crate::annot_props::Props;
use crate::edit::Tool;

/// What a tool takes from the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// The reader's pointer: select text, select and move annotations.
    Select,
    /// Marks selected text (a drag over text selects it, the release marks
    /// it; with a selection already made the tool applies at once).
    Selection,
    /// Over text: as [`Input::Selection`]; elsewhere a click places it.
    SelectionOrClick,
    /// Over text: as [`Input::Selection`]; elsewhere a drag marks a box.
    SelectionOrDrag,
    /// A click places it.
    Click,
    /// A drag draws it (a box, a line); a click gives a default size where
    /// the tool has one.
    Drag,
    /// Clicks add vertices; Enter, a double click or a click on the first
    /// vertex finishes.
    Poly,
    /// Freehand strokes.
    Freehand,
}

pub fn input_of(t: Tool) -> Input {
    match t {
        Tool::None => Input::Select,
        Tool::Highlight | Tool::Underline | Tool::StrikeOut | Tool::Squiggly | Tool::Replace => Input::Selection,
        Tool::Caret => Input::SelectionOrClick,
        Tool::Redact => Input::SelectionOrDrag,
        Tool::Note | Tool::Typewriter => Input::Click,
        Tool::Line
        | Tool::Arrow
        | Tool::Rect
        | Tool::Ellipse
        | Tool::TextBox
        | Tool::Callout
        | Tool::Stamp
        | Tool::Signature
        | Tool::Link
        | Tool::Distance => Input::Drag,
        Tool::Polygon | Tool::Polyline | Tool::Cloud | Tool::Perimeter | Tool::Area => Input::Poly,
        Tool::Ink => Input::Freehand,
    }
}

/// Every tool but the pointer, in the order of the toolbar.
pub const TOOLS: [Tool; 25] = [
    Tool::Highlight,
    Tool::Underline,
    Tool::StrikeOut,
    Tool::Squiggly,
    Tool::Caret,
    Tool::Replace,
    Tool::Note,
    Tool::TextBox,
    Tool::Typewriter,
    Tool::Callout,
    Tool::Ink,
    Tool::Line,
    Tool::Arrow,
    Tool::Rect,
    Tool::Ellipse,
    Tool::Polygon,
    Tool::Polyline,
    Tool::Cloud,
    Tool::Stamp,
    Tool::Signature,
    Tool::Redact,
    Tool::Link,
    Tool::Distance,
    Tool::Perimeter,
    Tool::Area,
];

/// The name of a tool in the settings file.
pub fn code(t: Tool) -> &'static str {
    match t {
        Tool::None => "pointer",
        Tool::Highlight => "highlight",
        Tool::Underline => "underline",
        Tool::StrikeOut => "strikeout",
        Tool::Squiggly => "squiggly",
        Tool::Caret => "caret",
        Tool::Replace => "replace",
        Tool::Note => "note",
        Tool::TextBox => "textbox",
        Tool::Typewriter => "typewriter",
        Tool::Callout => "callout",
        Tool::Ink => "ink",
        Tool::Line => "line",
        Tool::Arrow => "arrow",
        Tool::Rect => "rectangle",
        Tool::Ellipse => "ellipse",
        Tool::Polygon => "polygon",
        Tool::Polyline => "polyline",
        Tool::Cloud => "cloud",
        Tool::Stamp => "stamp",
        Tool::Signature => "signature",
        Tool::Redact => "redact",
        Tool::Link => "link",
        Tool::Distance => "distance",
        Tool::Perimeter => "perimeter",
        Tool::Area => "area",
    }
}

pub fn from_code(s: &str) -> Option<Tool> {
    let s = s.trim();
    if s == "pointer" {
        return Some(Tool::None);
    }
    TOOLS.into_iter().find(|&t| code(t) == s)
}

/// Groups of the annotation toolbar: one button each (the tool used last
/// of the group), the others in its flyout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Markup,
    Text,
    Shapes,
    Measure,
}

pub const GROUPS: [(Group, &[Tool]); 4] = [
    (Group::Markup, &[Tool::Underline, Tool::StrikeOut, Tool::Squiggly, Tool::Caret, Tool::Replace]),
    (Group::Text, &[Tool::TextBox, Tool::Typewriter, Tool::Callout]),
    (Group::Shapes, &[Tool::Line, Tool::Arrow, Tool::Rect, Tool::Ellipse, Tool::Polygon, Tool::Polyline, Tool::Cloud]),
    (Group::Measure, &[Tool::Distance, Tool::Perimeter, Tool::Area]),
];

pub fn group_of(t: Tool) -> Option<Group> {
    GROUPS.iter().find(|(_, ts)| ts.contains(&t)).map(|(g, _)| *g)
}

/// The tools of a group.
pub fn group_tools(g: Group) -> &'static [Tool] {
    GROUPS.iter().find(|(x, _)| *x == g).map_or(&[], |(_, ts)| ts)
}

// ------------------------------------------------------------ constraints

/// What Shift does while drawing with a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Constraint {
    None,
    /// Lines at multiples of 45°.
    Angle,
    /// Squares and circles.
    Square,
}

pub fn constraint_of(t: Tool) -> Constraint {
    match t {
        Tool::Line | Tool::Arrow | Tool::Distance | Tool::Polygon | Tool::Polyline | Tool::Cloud | Tool::Perimeter | Tool::Area => {
            Constraint::Angle
        }
        Tool::Rect | Tool::Ellipse | Tool::TextBox | Tool::Link | Tool::Stamp | Tool::Signature | Tool::Redact => Constraint::Square,
        _ => Constraint::None,
    }
}

/// `to` moved onto the nearest direction from `from` at a multiple of 45°
/// (projected, so the pointer's distance along it is kept).
pub fn snap_45(from: Point, to: Point) -> Point {
    let d = to - from;
    if d.hypot() < 1e-9 {
        return to;
    }
    let step = std::f64::consts::FRAC_PI_4;
    let a = (d.y.atan2(d.x) / step).round() * step;
    let dir = Vec2::new(a.cos(), a.sin());
    let p = from + dir * d.dot(dir).max(0.0);
    // Remove float noise on the axes.
    Point::new((p.x * 1e9).round() / 1e9, (p.y * 1e9).round() / 1e9)
}

/// `to` moved so that the box from `from` to it is a square (of the larger
/// side, in the direction of the pointer).
pub fn snap_square(from: Point, to: Point) -> Point {
    let d = to - from;
    let s = d.x.abs().max(d.y.abs());
    Point::new(from.x + s * d.x.signum(), from.y + s * d.y.signum())
}

/// The point a drag of `t` from `from` uses for the pointer at `to`.
pub fn constrain(t: Tool, from: Point, to: Point, shift: bool) -> Point {
    if !shift {
        return to;
    }
    match constraint_of(t) {
        Constraint::None => to,
        Constraint::Angle => snap_45(from, to),
        Constraint::Square => snap_square(from, to),
    }
}

/// A move from `from` to `to` kept to the horizontal or the vertical.
pub fn axis_lock(from: Point, to: Point) -> Point {
    let d = to - from;
    if d.x.abs() >= d.y.abs() {
        Point::new(to.x, from.y)
    } else {
        Point::new(from.x, to.y)
    }
}

/// Turning about `c` as the pointer goes from `from` to `to`: degrees,
/// counter-clockwise as shown (page space is y down), in (-180, 180];
/// `snap` rounds to 15°.
pub fn rotation_degrees(c: Point, from: Point, to: Point, snap: bool) -> f64 {
    let (a, b) = (from - c, to - c);
    if a.hypot() < 1e-9 || b.hypot() < 1e-9 {
        return 0.0;
    }
    let mut d = -(b.y.atan2(b.x) - a.y.atan2(a.x)).to_degrees();
    while d <= -180.0 {
        d += 360.0;
    }
    while d > 180.0 {
        d -= 360.0;
    }
    if snap {
        d = (d / 15.0).round() * 15.0;
    }
    d
}

/// Points moved by an arrow key: 1, with Shift 10.
pub fn nudge_step(shift: bool) -> f64 {
    if shift {
        10.0
    } else {
        1.0
    }
}

// --------------------------------------------------------------- gestures

/// A drag or a series of clicks in progress (page space).
#[derive(Debug, Clone, PartialEq)]
pub enum Gesture {
    /// Drawing a box or a line with `tool`.
    Draw { tool: Tool, page: usize, from: Point, to: Point },
    /// Clicking the vertices of a polygon or polyline; `to` follows the pointer.
    Poly { tool: Tool, page: usize, points: Vec<Point>, to: Point },
    /// Moving the selection.
    Move { page: usize, from: Point, to: Point },
    /// Dragging a handle of annotation `id`; `keep`: Shift keeps the proportions.
    Handle { page: usize, id: Id, handle: Handle, to: Point, keep: bool },
    /// Turning annotation `id` about `centre`.
    Rotate { page: usize, id: Id, centre: Point, from: Point, to: Point, snap: bool },
    /// A selection box; `add`: added to the selection (Shift).
    Marquee { page: usize, from: Point, to: Point, add: bool },
}

impl Gesture {
    pub fn page(&self) -> usize {
        match self {
            Gesture::Draw { page, .. }
            | Gesture::Poly { page, .. }
            | Gesture::Move { page, .. }
            | Gesture::Handle { page, .. }
            | Gesture::Rotate { page, .. }
            | Gesture::Marquee { page, .. } => *page,
        }
    }

    /// The pointer is at `p` (on this gesture's page), Shift held or not.
    pub fn update(&mut self, p: Point, shift: bool) {
        match self {
            Gesture::Draw { tool, from, to, .. } => *to = constrain(*tool, *from, p, shift),
            Gesture::Poly { tool, points, to, .. } => *to = points.last().map_or(p, |&l| constrain(*tool, l, p, shift)),
            Gesture::Move { from, to, .. } => *to = if shift { axis_lock(*from, p) } else { p },
            Gesture::Handle { to, keep, .. } => {
                *to = p;
                *keep = shift;
            }
            Gesture::Rotate { to, snap, .. } => {
                *to = p;
                *snap = shift;
            }
            Gesture::Marquee { to, .. } => *to = p,
        }
    }
}

/// Fewest vertices of a polygon tool.
pub fn min_points(t: Tool) -> usize {
    match t {
        Tool::Polyline | Tool::Perimeter => 2,
        _ => 3,
    }
}

/// Whether the tool draws a closed figure.
pub fn closes(t: Tool) -> bool {
    matches!(t, Tool::Polygon | Tool::Cloud | Tool::Area)
}

/// A click at `p` while a polygon is drawn. Returns whether it finishes
/// it: a double click (its first click already added the vertex), or a
/// click within `tol` of the first vertex of a closed figure. Otherwise the
/// vertex is added.
pub fn poly_click(t: Tool, points: &mut Vec<Point>, p: Point, double: bool, tol: f64) -> bool {
    if double && points.len() >= min_points(t) {
        return true;
    }
    if closes(t) && points.len() >= min_points(t) && (points[0] - p).hypot() <= tol {
        return true;
    }
    // A vertex on top of the last one (a click that did not move) is not a new one.
    if points.last().is_some_and(|l| (*l - p).hypot() <= 1e-6) {
        return false;
    }
    points.push(p);
    false
}

// -------------------------------------------------------------- operations

/// The box of a drag, `None` for a click (shorter than `min` points).
pub fn drag_box(from: Point, to: Point, min: f64) -> Option<Rect> {
    let r = Rect::from_points(from, to);
    (r.width() >= min || r.height() >= min).then_some(r)
}

/// Default sizes, points.
pub const TEXT_BOX: (f64, f64) = (180.0, 44.0);
pub const SIGNATURE_WIDTH: f64 = 160.0;

/// The box a text box takes: the drag, or for a click the default size
/// from the click down and right.
pub fn text_box_rect(from: Point, to: Point, min: f64) -> Rect {
    drag_box(from, to, min).unwrap_or_else(|| Rect::new(from.x, from.y, from.x + TEXT_BOX.0, from.y + TEXT_BOX.1))
}

/// The box of a callout drawn from its tip `tip` to `to` (where the box
/// goes, centred there); a click puts the box above right of the tip.
pub fn callout_rect(tip: Point, to: Point, min: f64) -> Rect {
    let c = if (to - tip).hypot() >= min { to } else { tip + Vec2::new(40.0 + TEXT_BOX.0 * 0.5, -(50.0 + TEXT_BOX.1 * 0.5)) };
    Rect::new(c.x - TEXT_BOX.0 * 0.5, c.y - TEXT_BOX.1 * 0.5, c.x + TEXT_BOX.0 * 0.5, c.y + TEXT_BOX.1 * 0.5)
}

/// The box a typewriter text is edited in at `at` (its upper left).
pub fn typewriter_rect(at: Point, size: f64) -> Rect {
    Rect::new(at.x, at.y, at.x + 240.0, at.y + size.max(4.0) * 1.6)
}

/// The box a signature or an image stamp goes into: the drag, or for a
/// click the default width from the click (the height follows the image).
pub fn image_rect(from: Point, to: Point, min: f64) -> Rect {
    drag_box(from, to, min).unwrap_or_else(|| Rect::new(from.x - SIGNATURE_WIDTH * 0.5, from.y, from.x + SIGNATURE_WIDTH * 0.5, from.y))
}

/// The shape a drawing tool makes from its points (`None`: not enough of
/// them, or a box of no size).
pub fn shape_spec(t: Tool, page: usize, points: &[Point], props: &Props, scale: &MeasureScale) -> Option<ShapeSpec> {
    let c = props.color;
    let two = |min: f64| -> Option<(Point, Point)> {
        let (a, b) = (*points.first()?, *points.last()?);
        ((b - a).hypot() >= min).then_some((a, b))
    };
    let mut spec = match t {
        Tool::Line | Tool::Distance => {
            let (a, b) = two(1.0)?;
            ShapeSpec::line(page, a, b, c)
        }
        Tool::Arrow => {
            let (a, b) = two(1.0)?;
            ShapeSpec::arrow(page, a, b, c)
        }
        Tool::Rect | Tool::Ellipse => {
            let (a, b) = two(1.0)?;
            let r = Rect::from_points(a, b);
            if r.width() < 1.0 || r.height() < 1.0 {
                return None;
            }
            if t == Tool::Rect {
                ShapeSpec::rect(page, r, c)
            } else {
                ShapeSpec::ellipse(page, r, c)
            }
        }
        Tool::Polygon | Tool::Area | Tool::Cloud | Tool::Polyline | Tool::Perimeter => {
            if points.len() < min_points(t) {
                return None;
            }
            let v = points.to_vec();
            match t {
                Tool::Polyline | Tool::Perimeter => ShapeSpec::polyline(page, v, c),
                Tool::Cloud => ShapeSpec::cloud(page, v, c),
                _ => ShapeSpec::polygon(page, v, c),
            }
        }
        _ => return None,
    };
    let caps = crate::annot_props::caps_for_tool(t);
    spec.opacity = props.opacity;
    spec.border = props.border();
    if t == Tool::Cloud && spec.border.cloudy.is_none() {
        spec.border.cloudy = Some(1.0);
    }
    if caps.fill {
        spec.interior = props.fill;
    }
    if caps.endings {
        spec.endings = props.endings;
    }
    if matches!(t, Tool::Distance | Tool::Perimeter | Tool::Area) {
        spec = spec.measured(scale.clone());
    }
    Some(spec)
}

/// A free text of `t` (text box, typewriter, callout) with `text`.
pub fn free_text_spec(t: Tool, page: usize, rect: Rect, tip: Option<Point>, text: &str, props: &Props) -> FreeTextSpec {
    let style = props.text;
    let mut spec = match (t, tip) {
        (Tool::Typewriter, _) => FreeTextSpec::typewriter(page, Point::new(rect.x0, rect.y0), text, style),
        (Tool::Callout, Some(tip)) => {
            let mut s = FreeTextSpec::callout(page, rect, tip, text, style);
            s.ending = props.endings[1];
            s
        }
        _ => FreeTextSpec::text_box(page, rect, text, style),
    };
    spec.opacity = props.opacity;
    if t != Tool::Typewriter {
        spec.border = props.border();
        spec.border_color = (props.width > 0.0).then_some(props.color);
        spec.fill = props.fill;
    }
    spec
}

/// A caret at `at` (the insertion point on the baseline) for text of
/// `size` points.
pub fn caret_spec(at: Point, size: f64, props: &Props, contents: &str) -> CaretSpec {
    CaretSpec { at, size: size.clamp(6.0, 48.0), color: props.color, contents: contents.into() }
}

/// Where a caret goes after a line of selected text (`r`, page space):
/// at its right end, on the baseline, the line's height.
pub fn caret_after(r: Rect) -> (Point, f64) {
    (Point::new(r.x1, r.y1 - r.height() * 0.18), r.height())
}

/// The last line of a selection: the lowest, then the rightmost.
pub fn last_line(rects: &[Rect]) -> Option<Rect> {
    rects.iter().copied().max_by(|a, b| a.y0.total_cmp(&b.y0).then(a.x1.total_cmp(&b.x1)))
}

/// Quadrilaterals (upper left, upper right, lower left, lower right) of
/// rectangles, as redaction marks take them.
pub fn quads(rects: &[Rect]) -> Vec<[Point; 4]> {
    rects
        .iter()
        .filter(|r| r.width() > 0.0 && r.height() > 0.0)
        .map(|r| [Point::new(r.x0, r.y0), Point::new(r.x1, r.y0), Point::new(r.x0, r.y1), Point::new(r.x1, r.y1)])
        .collect()
}

pub fn redact_style(props: &Props) -> RedactStyle {
    RedactStyle { outline: props.color, interior: props.fill, ..Default::default() }
}

pub fn link_style(props: &Props) -> LinkStyle {
    LinkStyle { width: props.width.max(0.0), color: props.color, dashed: props.dashed, ..Default::default() }
}

/// Redaction marks over `rects` of `page`.
pub fn redact_op(page: usize, rects: &[Rect], props: &Props) -> Option<AnnotOp> {
    let q = quads(rects);
    (!q.is_empty()).then(|| AnnotOp::Redact { page, quads: q, style: redact_style(props) })
}

/// The opacity a text markup (highlight, underline, strike-out, squiggly)
/// is made with: the tool's, 1 (none written) when it is opaque.
pub fn creation_opacity(props: &Props) -> f32 {
    if props.opacity < 0.999 {
        props.opacity
    } else {
        1.0
    }
}

/// The edits that give a new annotation of `t` the properties the
/// operation itself does not take (notes, ink: their opacity; text
/// markups take theirs at creation, [`creation_opacity`]).
pub fn after_create(t: Tool, props: &Props) -> Vec<AnnotEdit> {
    let mut out = Vec::new();
    let takes_opacity = matches!(t, Tool::Note | Tool::Ink | Tool::Caret | Tool::Replace | Tool::Signature | Tool::Stamp);
    if takes_opacity && props.opacity < 0.999 {
        out.push(AnnotEdit::Opacity(props.opacity));
    }
    // (`add_ink` takes the width; a dash comes as an edit.)
    if t == Tool::Ink && props.dashed {
        out.push(AnnotEdit::Border(props.border()));
    }
    out
}

// ---------------------------------------------------------------- picking

/// The annotations a selection box touches (not hidden ones, replies,
/// links or popups).
pub fn marquee_pick(annots: &[Annotation], r: Rect) -> Vec<Id> {
    annots
        .iter()
        .filter(|a| !a.is_hidden() && !a.is_reply() && !matches!(a.subtype, Subtype::Link | Subtype::Popup | Subtype::Widget))
        .filter(|a| {
            let b = a.geometry_bounds();
            b.x0 <= r.x1 && b.x1 >= r.x0 && b.y0 <= r.y1 && b.y1 >= r.y0
        })
        .map(|a| a.id)
        .collect()
}

/// Add `id` to the selection, or take it out when it is in it.
pub fn toggle(ids: &mut Vec<Id>, id: Id) {
    match ids.iter().position(|&x| x == id) {
        Some(i) => {
            ids.remove(i);
        }
        None => ids.push(id),
    }
}

/// Where the turning handle of `a` is: `dist` points beyond its top
/// handle, away from the centre (`None`: it does not turn, or is locked).
pub fn rotate_handle(a: &Annotation, dist: f64) -> Option<Point> {
    if !a.can_rotate() || a.is_locked() {
        return None;
    }
    let hs = a.handles();
    let top = hs.iter().find(|(h, _)| *h == Handle::Top)?.1;
    let bottom = hs.iter().find(|(h, _)| *h == Handle::Bottom)?.1;
    let c = top.midpoint(bottom);
    let d = top - c;
    let dir = if d.hypot() < 1e-9 { Vec2::new(0.0, -1.0) } else { d / d.hypot() };
    Some(top + dir * dist)
}

/// The centre `a` turns about.
pub fn rotate_centre(a: &Annotation) -> Point {
    match &a.shape {
        Shape::Box { inner } => inner.center(),
        _ => a.geometry_bounds().center(),
    }
}

/// The handles shown on a selected annotation: none on a locked one, the
/// box handles only where it can be resized.
pub fn visible_handles(a: &Annotation) -> Vec<(Handle, Point)> {
    if a.is_locked() {
        return Vec::new();
    }
    let resize = a.can_resize();
    a.handles().into_iter().filter(|(h, _)| resize || matches!(h, Handle::Vertex(_) | Handle::Callout(_))).collect()
}

/// What a press at `p` on the selected annotation `a` grabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grab {
    Handle(Handle),
    Rotate,
}

pub fn grab_at(a: &Annotation, p: Point, tol: f64, rotate_dist: f64) -> Option<Grab> {
    if rotate_handle(a, rotate_dist).is_some_and(|q| (q - p).hypot() <= tol) {
        return Some(Grab::Rotate);
    }
    let hs = visible_handles(a);
    // Vertices first: they may sit on the box handles' lines.
    hs.iter()
        .filter(|(h, _)| matches!(h, Handle::Vertex(_) | Handle::Callout(_)))
        .chain(hs.iter().filter(|(h, _)| !matches!(h, Handle::Vertex(_) | Handle::Callout(_))))
        .find(|(_, q)| (*q - p).hypot() <= tol)
        .map(|(h, _)| Grab::Handle(*h))
}

/// The cursor over a handle (`editui::Geometry::cursor`): 4 ↘↖, 5 ↗↙, 6 ↔,
/// 7 ↕, 2 a cross for vertices; `quarter`: the view is turned by 90° or
/// 270°, which swaps them.
pub fn handle_cursor(h: Handle, quarter: bool) -> u8 {
    let c = match h {
        Handle::TopLeft | Handle::BottomRight => 4,
        Handle::TopRight | Handle::BottomLeft => 5,
        Handle::Left | Handle::Right => 6,
        Handle::Top | Handle::Bottom => 7,
        Handle::Vertex(_) | Handle::Callout(_) => return 2,
    };
    if quarter {
        match c {
            4 => 5,
            5 => 4,
            6 => 7,
            _ => 6,
        }
    } else {
        c
    }
}

// ---------------------------------------------------------------- outlines

/// Closed outline of a rectangle (first point repeated).
pub fn rect_path(r: Rect) -> Vec<Point> {
    vec![Point::new(r.x0, r.y0), Point::new(r.x1, r.y0), Point::new(r.x1, r.y1), Point::new(r.x0, r.y1), Point::new(r.x0, r.y0)]
}

/// An ellipse in `r` as a closed polyline of `n` segments.
pub fn ellipse_path(r: Rect, n: usize) -> Vec<Point> {
    let c = r.center();
    let (a, b) = (r.width() * 0.5, r.height() * 0.5);
    (0..=n.max(8))
        .map(|i| {
            let t = i as f64 / n.max(8) as f64 * std::f64::consts::TAU;
            Point::new(c.x + a * t.cos(), c.y + b * t.sin())
        })
        .collect()
}

/// The two barbs of an open arrow at `tip`, coming from `from`.
pub fn arrow_barbs(from: Point, tip: Point, size: f64) -> Vec<Point> {
    let d = tip - from;
    let l = d.hypot();
    if l < 1e-9 {
        return Vec::new();
    }
    let u = d / l;
    let n = Vec2::new(-u.y, u.x);
    let back = tip - u * size;
    vec![back + n * size * 0.5, tip, back - n * size * 0.5]
}

/// The outline of an annotation's geometry (page space): closed paths
/// repeat their first point.
pub fn outline(a: &Annotation) -> Vec<Vec<Point>> {
    let close = |mut v: Vec<Point>| {
        if let Some(&f) = v.first() {
            v.push(f);
        }
        v
    };
    match &a.shape {
        Shape::Rect => vec![rect_path(a.rect)],
        Shape::Box { inner } => {
            let m = Affine::rotate_about(-a.rotation.to_radians(), inner.center());
            let mut out = vec![rect_path(*inner).into_iter().map(|p| m * p).collect()];
            if !a.callout.is_empty() {
                out.push(a.callout.clone());
            }
            out
        }
        Shape::Quads(qs) => qs.iter().map(|q| close(vec![q[0], q[1], q[3], q[2]])).collect(),
        Shape::Line { start, end } => vec![vec![*start, *end]],
        Shape::Path { points, closed } => vec![if *closed { close(points.clone()) } else { points.clone() }],
        Shape::Ink(strokes) => strokes.clone(),
    }
}

/// The outline of `a` as `e` (a move, resize, vertex move or turn) would
/// leave it, for the preview while dragging.
pub fn outline_after(a: &Annotation, e: &AnnotEdit) -> Vec<Vec<Point>> {
    let map = |paths: Vec<Vec<Point>>, m: Affine| paths.into_iter().map(|p| p.into_iter().map(|q| m * q).collect()).collect();
    match e {
        AnnotEdit::Transform(m) => map(outline(a), *m),
        AnnotEdit::Rotate(deg) => map(outline(a), Affine::rotate_about(-deg.to_radians(), rotate_centre(a))),
        AnnotEdit::MoveVertex { index, to } => {
            let mut b = a.clone();
            match &mut b.shape {
                Shape::Line { start, end } => {
                    if *index == 0 {
                        *start = *to;
                    } else {
                        *end = *to;
                    }
                }
                Shape::Path { points, .. } => {
                    if let Some(p) = points.get_mut(*index) {
                        *p = *to;
                    }
                }
                _ => {}
            }
            outline(&b)
        }
        AnnotEdit::MoveCallout { index, to } => {
            let mut b = a.clone();
            if let Some(p) = b.callout.get_mut(*index) {
                *p = *to;
            }
            outline(&b)
        }
        _ => outline(a),
    }
}

/// What a drawing gesture shows while it lasts: paths (polylines, page
/// space) in the tool's colour, and boxes shown as outlines.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Preview {
    pub paths: Vec<Vec<Point>>,
    pub boxes: Vec<Rect>,
}

pub fn preview(g: &Gesture, props: &Props, min: f64) -> Preview {
    let mut out = Preview::default();
    match g {
        Gesture::Draw { tool, from, to, .. } => match tool {
            Tool::Line | Tool::Arrow | Tool::Distance => {
                out.paths.push(vec![*from, *to]);
                let size = (props.width * 4.0).max(8.0);
                let e = if *tool == Tool::Arrow { [LineEnding::None, LineEnding::OpenArrow] } else { props.endings };
                if e[1] != LineEnding::None {
                    out.paths.push(arrow_barbs(*from, *to, size));
                }
                if e[0] != LineEnding::None {
                    out.paths.push(arrow_barbs(*to, *from, size));
                }
            }
            Tool::Rect => out.paths.push(rect_path(Rect::from_points(*from, *to))),
            Tool::Ellipse => out.paths.push(ellipse_path(Rect::from_points(*from, *to), 48)),
            Tool::Callout => {
                let r = callout_rect(*from, *to, min);
                out.boxes.push(r);
                let near = Point::new(from.x.clamp(r.x0, r.x1), from.y.clamp(r.y0, r.y1));
                out.paths.push(vec![*from, near]);
            }
            Tool::TextBox => out.boxes.push(text_box_rect(*from, *to, min)),
            _ => {
                if let Some(r) = drag_box(*from, *to, min) {
                    out.boxes.push(r);
                }
            }
        },
        Gesture::Poly { tool, points, to, .. } => {
            let mut v = points.clone();
            v.push(*to);
            out.paths.push(v);
            if closes(*tool) && points.len() >= 2 {
                out.paths.push(vec![*to, points[0]]);
            }
        }
        Gesture::Marquee { from, to, .. } => out.boxes.push(Rect::from_points(*from, *to)),
        _ => {}
    }
    out
}

/// The edit a handle or turn gesture ends in on `a`.
pub fn gesture_edit(a: &Annotation, g: &Gesture) -> Option<AnnotEdit> {
    match g {
        Gesture::Handle { handle, to, keep, .. } => Some(a.resize(*handle, *to, *keep)),
        Gesture::Rotate { centre, from, to, snap, .. } => {
            let d = rotation_degrees(*centre, *from, *to, *snap);
            (d.abs() > 1e-6).then_some(AnnotEdit::Rotate(d))
        }
        Gesture::Move { from, to, .. } => {
            let v = *to - *from;
            (v.hypot() > 1e-6).then(|| a.moved(v))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Point, b: Point) -> bool {
        (a - b).hypot() < 1e-6
    }

    #[test]
    fn every_tool_has_a_code_and_an_input() {
        for t in TOOLS {
            assert_eq!(from_code(code(t)), Some(t), "{t:?}");
            let _ = input_of(t);
        }
        assert_eq!(from_code("pointer"), Some(Tool::None));
        assert_eq!(from_code("nonsense"), None);
        for (g, ts) in GROUPS {
            for &t in ts {
                assert_eq!(group_of(t), Some(g));
            }
        }
        assert_eq!(group_of(Tool::Highlight), None, "highlight has its own button");
    }

    #[test]
    fn shift_constrains_lines_to_45_degrees_and_boxes_to_squares() {
        let o = Point::new(10.0, 10.0);
        assert!(close(snap_45(o, Point::new(110.0, 14.0)), Point::new(110.0, 10.0)));
        assert!(close(snap_45(o, Point::new(12.0, 90.0)), Point::new(10.0, 90.0)));
        let d = snap_45(o, Point::new(60.0, 55.0));
        assert!(((d.x - o.x) - (d.y - o.y)).abs() < 1e-6, "{d:?}");
        assert!(close(snap_square(o, Point::new(40.0, 20.0)), Point::new(40.0, 40.0)));
        assert!(close(snap_square(o, Point::new(-20.0, 0.0)), Point::new(-20.0, -20.0)));
        assert!(close(constrain(Tool::Rect, o, Point::new(40.0, 20.0), false), Point::new(40.0, 20.0)));
        assert!(close(constrain(Tool::Ellipse, o, Point::new(40.0, 20.0), true), Point::new(40.0, 40.0)));
        assert!(close(constrain(Tool::Arrow, o, Point::new(110.0, 14.0), true), Point::new(110.0, 10.0)));
        assert!(close(axis_lock(o, Point::new(50.0, 14.0)), Point::new(50.0, 10.0)));
        assert!(close(axis_lock(o, Point::new(12.0, 50.0)), Point::new(10.0, 50.0)));
    }

    #[test]
    fn turning_counts_counter_clockwise_as_shown() {
        let c = Point::new(0.0, 0.0);
        // Page space is y down: from the right to the top is a quarter turn
        // counter-clockwise on screen.
        let d = rotation_degrees(c, Point::new(10.0, 0.0), Point::new(0.0, -10.0), false);
        assert!((d - 90.0).abs() < 1e-9, "{d}");
        let d = rotation_degrees(c, Point::new(10.0, 0.0), Point::new(10.0, 1.0), false);
        assert!(d < 0.0 && d > -10.0);
        assert_eq!(rotation_degrees(c, Point::new(10.0, 0.0), Point::new(10.0, -2.0), true), 15.0);
        assert_eq!(rotation_degrees(c, c, Point::new(1.0, 1.0), false), 0.0);
    }

    #[test]
    fn polygons_finish_on_a_double_click_or_back_at_the_start() {
        let mut pts = vec![Point::new(0.0, 0.0)];
        assert!(!poly_click(Tool::Polygon, &mut pts, Point::new(50.0, 0.0), false, 4.0));
        assert!(!poly_click(Tool::Polygon, &mut pts, Point::new(50.0, 50.0), false, 4.0));
        assert_eq!(pts.len(), 3);
        // Back at the first vertex: closed, no new vertex.
        assert!(poly_click(Tool::Polygon, &mut pts, Point::new(1.0, 1.0), false, 4.0));
        assert_eq!(pts.len(), 3);
        // A polyline does not close at its start; a double click ends it.
        let mut pts = vec![Point::new(0.0, 0.0)];
        assert!(!poly_click(Tool::Polyline, &mut pts, Point::new(50.0, 0.0), false, 4.0));
        assert!(!poly_click(Tool::Polyline, &mut pts, Point::new(0.5, 0.5), false, 4.0));
        assert!(poly_click(Tool::Polyline, &mut pts, Point::new(0.5, 0.5), true, 4.0));
        // A double click with too few vertices goes on.
        let mut pts = vec![Point::new(0.0, 0.0)];
        assert!(!poly_click(Tool::Area, &mut pts, Point::new(9.0, 0.0), true, 4.0));
    }

    #[test]
    fn gestures_follow_the_pointer_with_their_constraints() {
        let mut g = Gesture::Draw { tool: Tool::Rect, page: 2, from: Point::new(0.0, 0.0), to: Point::ZERO };
        g.update(Point::new(30.0, 10.0), true);
        assert_eq!(g, Gesture::Draw { tool: Tool::Rect, page: 2, from: Point::ZERO, to: Point::new(30.0, 30.0) });
        assert_eq!(g.page(), 2);
        let mut g = Gesture::Poly { tool: Tool::Polyline, page: 0, points: vec![Point::ZERO], to: Point::ZERO };
        g.update(Point::new(40.0, 3.0), true);
        assert!(matches!(g, Gesture::Poly { to, .. } if close(to, Point::new(40.0, 0.0))));
        let mut g = Gesture::Move { page: 0, from: Point::ZERO, to: Point::ZERO };
        g.update(Point::new(5.0, 30.0), true);
        assert!(matches!(g, Gesture::Move { to, .. } if close(to, Point::new(0.0, 30.0))));
    }

    #[test]
    fn drags_and_clicks_give_boxes() {
        let a = Point::new(100.0, 100.0);
        assert_eq!(drag_box(a, Point::new(101.0, 101.0), 3.0), None);
        assert_eq!(drag_box(a, Point::new(50.0, 140.0), 3.0), Some(Rect::new(50.0, 100.0, 100.0, 140.0)));
        assert_eq!(text_box_rect(a, a, 3.0), Rect::new(100.0, 100.0, 280.0, 144.0));
        let c = callout_rect(a, a, 3.0);
        assert!(c.x0 > a.x && c.y1 < a.y, "the box goes above right of the tip: {c:?}");
        let c = callout_rect(a, Point::new(300.0, 300.0), 3.0);
        assert_eq!(c.center(), Point::new(300.0, 300.0));
        let s = image_rect(a, a, 3.0);
        assert_eq!((s.width(), s.height()), (SIGNATURE_WIDTH, 0.0));
    }

    #[test]
    fn shapes_take_the_tool_properties() {
        let scale = MeasureScale::per_mm(1.0, "mm");
        let mut p = crate::annot_props::default_props(Tool::Rect);
        p.fill = Some([0.0, 1.0, 0.0]);
        p.width = 3.0;
        p.opacity = 0.5;
        let s = shape_spec(Tool::Rect, 1, &[Point::new(0.0, 0.0), Point::new(50.0, 40.0)], &p, &scale).unwrap();
        assert_eq!((s.page, s.interior, s.border.width, s.opacity), (1, Some([0.0, 1.0, 0.0]), 3.0, 0.5));
        assert!(shape_spec(Tool::Rect, 1, &[Point::ZERO, Point::new(50.0, 0.2)], &p, &scale).is_none(), "no height");
        let p = crate::annot_props::default_props(Tool::Arrow);
        let s = shape_spec(Tool::Arrow, 0, &[Point::ZERO, Point::new(50.0, 0.0)], &p, &scale).unwrap();
        assert_eq!(s.endings[1], LineEnding::OpenArrow);
        let p = crate::annot_props::default_props(Tool::Distance);
        let s = shape_spec(Tool::Distance, 0, &[Point::ZERO, Point::new(72.0, 0.0)], &p, &scale).unwrap();
        assert!(s.measure.is_some() && s.caption);
        let p = crate::annot_props::default_props(Tool::Cloud);
        let s = shape_spec(Tool::Cloud, 0, &[Point::ZERO, Point::new(50.0, 0.0), Point::new(20.0, 40.0)], &p, &scale).unwrap();
        assert!(s.border.cloudy.is_some());
        assert!(shape_spec(Tool::Area, 0, &[Point::ZERO, Point::new(50.0, 0.0)], &p, &scale).is_none(), "two vertices are no area");
        assert!(shape_spec(Tool::Perimeter, 0, &[Point::ZERO, Point::new(50.0, 0.0)], &p, &scale).is_some_and(|s| s.measure.is_some()));
    }

    #[test]
    fn free_text_carets_and_redactions() {
        let p = crate::annot_props::default_props(Tool::Callout);
        let s = free_text_spec(Tool::Callout, 0, Rect::new(0.0, 0.0, 100.0, 40.0), Some(Point::new(-50.0, 80.0)), "Bok", &p);
        assert_eq!((s.callout_tip, s.text.as_str()), (Some(Point::new(-50.0, 80.0)), "Bok"));
        let p = crate::annot_props::default_props(Tool::Typewriter);
        let s = free_text_spec(Tool::Typewriter, 0, Rect::new(10.0, 20.0, 100.0, 40.0), None, "x", &p);
        assert_eq!((s.rect.x0, s.rect.y0, s.border_color), (10.0, 20.0, None));
        let line = last_line(&[Rect::new(0.0, 0.0, 100.0, 12.0), Rect::new(0.0, 14.0, 60.0, 26.0)]).unwrap();
        assert_eq!(line, Rect::new(0.0, 14.0, 60.0, 26.0));
        let (at, size) = caret_after(line);
        assert_eq!((at.x, size), (60.0, 12.0));
        assert!(at.y < 26.0 && at.y > 14.0);
        let p = crate::annot_props::default_props(Tool::Redact);
        let op = redact_op(3, &[Rect::new(0.0, 0.0, 10.0, 5.0), Rect::new(0.0, 0.0, 0.0, 5.0)], &p).unwrap();
        assert!(matches!(op, AnnotOp::Redact { page: 3, ref quads, .. } if quads.len() == 1));
        assert!(redact_op(0, &[], &p).is_none());
    }

    fn annot(shape: Shape, subtype: Subtype) -> Annotation {
        let doc = pdfrust_scene::Document::from_bytes(std::sync::Arc::new(crate::edit::tests::one_page_pdf())).unwrap();
        let mut s = pdfrust_annot::EditSession::new(doc).unwrap();
        let id = s.add_shape(&ShapeSpec::rect(0, Rect::new(10.0, 10.0, 60.0, 40.0), [1.0, 0.0, 0.0])).unwrap();
        let mut a = s.annotation(0, id).unwrap();
        a.shape = shape;
        a.subtype = subtype;
        a
    }

    #[test]
    fn picking_handles_and_outlines() {
        let a = annot(Shape::Box { inner: Rect::new(10.0, 10.0, 60.0, 40.0) }, Subtype::Square);
        assert_eq!(marquee_pick(std::slice::from_ref(&a), Rect::new(0.0, 0.0, 12.0, 12.0)), vec![a.id]);
        assert!(marquee_pick(std::slice::from_ref(&a), Rect::new(70.0, 0.0, 90.0, 12.0)).is_empty());
        let mut ids = vec![a.id];
        toggle(&mut ids, a.id);
        assert!(ids.is_empty());
        toggle(&mut ids, a.id);
        assert_eq!(ids, vec![a.id]);
        // Box handles of a resizable shape; a square does not turn.
        assert_eq!(visible_handles(&a).len(), 8);
        assert_eq!(grab_at(&a, Point::new(60.5, 40.5), 2.0, 20.0), Some(Grab::Handle(Handle::BottomRight)));
        assert_eq!(rotate_handle(&a, 20.0), None);
        // A stamp turns: its handle is above the top.
        let s = annot(Shape::Box { inner: Rect::new(10.0, 10.0, 60.0, 40.0) }, Subtype::Stamp);
        let r = rotate_handle(&s, 20.0).unwrap();
        assert!(close(r, Point::new(35.0, -10.0)), "{r:?}");
        assert_eq!(grab_at(&s, Point::new(35.0, -9.0), 2.0, 20.0), Some(Grab::Rotate));
        // Locked: nothing to grab.
        let mut l = s.clone();
        l.flags |= pdfrust_annot::annot_flags::LOCKED as u32;
        assert!(visible_handles(&l).is_empty() && grab_at(&l, Point::new(35.0, -10.0), 2.0, 20.0).is_none());
        // Outlines follow a move.
        let o = outline_after(&a, &a.moved(Vec2::new(5.0, 0.0)));
        assert!(close(o[0][0], Point::new(15.0, 10.0)), "{o:?}");
        let line = annot(Shape::Line { start: Point::ZERO, end: Point::new(10.0, 0.0) }, Subtype::Line);
        let o = outline_after(&line, &AnnotEdit::MoveVertex { index: 1, to: Point::new(20.0, 5.0) });
        assert_eq!(o, vec![vec![Point::ZERO, Point::new(20.0, 5.0)]]);
        assert_eq!(handle_cursor(Handle::TopLeft, false), 4);
        assert_eq!(handle_cursor(Handle::TopLeft, true), 5);
        assert_eq!(handle_cursor(Handle::Left, true), 7);
        assert_eq!(handle_cursor(Handle::Vertex(0), true), 2);
    }

    #[test]
    fn previews_show_what_is_drawn() {
        let p = crate::annot_props::default_props(Tool::Arrow);
        let g = Gesture::Draw { tool: Tool::Arrow, page: 0, from: Point::ZERO, to: Point::new(100.0, 0.0) };
        let pv = preview(&g, &p, 3.0);
        assert_eq!(pv.paths.len(), 2, "the line and its arrow head");
        let g = Gesture::Poly { tool: Tool::Polygon, page: 0, points: vec![Point::ZERO, Point::new(10.0, 0.0)], to: Point::new(5.0, 5.0) };
        assert_eq!(preview(&g, &p, 3.0).paths.len(), 2, "the open path and the closing segment");
        let g = Gesture::Draw { tool: Tool::Link, page: 0, from: Point::ZERO, to: Point::new(1.0, 1.0) };
        assert!(preview(&g, &p, 3.0).boxes.is_empty(), "a click has no box yet");
        assert_eq!(ellipse_path(Rect::new(0.0, 0.0, 10.0, 10.0), 16).len(), 17);
    }
}
