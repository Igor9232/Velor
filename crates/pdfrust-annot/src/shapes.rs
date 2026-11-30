//! Markup and drawing annotations: squiggly underlines, carets (with
//! replacement text), lines and arrows (all line endings, leader lines,
//! captions), squares, circles, polygons, polylines, clouds, ink, and the
//! measurement variants (distance, perimeter, area with `/Measure`). Each
//! appearance is drawn from the annotation's properties, so every change
//! draws it again the same way.

use pdfrust_core::kurbo::{Affine, Point, Rect, Vec2};

use crate::draw::{self, Pen};
use crate::font::{Encoder, StdFont};
use crate::model::{bbox_of, color_obj, page_rotation, write_border, Annotation, Border, Built, Leader, LineEnding, Rd, Shape, Subtype};
use crate::obj::{Dict, Id, Obj};
use crate::session::{EditSession, PageGeo};

/// A scale for measuring: real-world units per point of the page.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasureScale {
    /// Units (`unit`) per point (page space, `/UserUnit` applied).
    pub factor: f64,
    /// The unit shown, e.g. `mm`, `m`, `ft`.
    pub unit: String,
    /// The scale as text (`/R`), e.g. `1 cm = 1 m`.
    pub ratio: String,
    /// Decimal places shown.
    pub precision: u32,
    /// Show `12,5` instead of `12.5`.
    pub decimal_comma: bool,
}

impl MeasureScale {
    /// A scale where one millimetre of paper is `real` units (e.g. a
    /// 1:100 drawing in metres: `per_mm(0.1, "m")`).
    pub fn per_mm(real: f64, unit: &str) -> Self {
        MeasureScale { factor: real * 25.4 / 72.0, unit: unit.into(), ratio: format!("1 mm = {} {unit}", trim_num(real)), precision: 2, decimal_comma: false }
    }

    /// `value` formatted in this scale (with the unit, `²` for areas).
    pub fn format(&self, value: f64, area: bool) -> String {
        let mut s = format!("{:.*}", self.precision as usize, value);
        if self.decimal_comma {
            s = s.replace('.', ",");
        }
        if area {
            format!("{s} {}²", self.unit)
        } else {
            format!("{s} {}", self.unit)
        }
    }
}

fn trim_num(v: f64) -> String {
    let s = format!("{v:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The measured value of an annotation (page-space geometry): length of a
/// line or polyline, area of a polygon.
pub fn measured_value(a: &Annotation) -> Option<(f64, bool)> {
    let m = a.measure.as_ref()?;
    match &a.shape {
        Shape::Line { start, end } => Some(((*end - *start).hypot() * m.factor, false)),
        Shape::Path { points, closed: false } => Some((points.windows(2).map(|w| (w[1] - w[0]).hypot()).sum::<f64>() * m.factor, false)),
        Shape::Path { points, closed: true } => Some((draw::signed_area(points).abs() * m.factor * m.factor, true)),
        _ => None,
    }
}

/// `a` with its contents set to its measured value.
pub(crate) fn remeasure(a: &Annotation) -> Annotation {
    let mut a = a.clone();
    if let (Some(m), Some((v, area))) = (a.measure.clone(), measured_value(&a)) {
        a.contents = m.format(v, area);
    }
    a
}

pub(crate) fn read_measure(r: &Rd<'_>, unit: f64) -> Option<MeasureScale> {
    let m = r.dict("Measure")?;
    let mr = Rd { s: r.s, d: &m };
    let x = match mr.obj("X") {
        Some(Obj::Array(a)) => a.first().and_then(|o| r.s.resolve(o)).and_then(|o| o.as_dict().cloned())?,
        _ => return None,
    };
    let xr = Rd { s: r.s, d: &x };
    let c = xr.f("C").unwrap_or(1.0);
    let d = xr.f("D").unwrap_or(100.0).max(1.0);
    Some(MeasureScale {
        factor: c / unit,
        unit: xr.text("U").unwrap_or_default(),
        ratio: mr.text("R").unwrap_or_default(),
        precision: d.log10().round().clamp(0.0, 9.0) as u32,
        decimal_comma: xr.text("RD").as_deref() == Some(","),
    })
}

fn number_format(unit: &str, c: f64, m: &MeasureScale) -> Obj {
    let mut nf = Dict::new()
        .with("Type", Obj::name("NumberFormat"))
        .with("U", Obj::text(unit))
        .with("C", Obj::num(c))
        .with("F", Obj::name("D"))
        .with("D", Obj::Int(10i64.pow(m.precision.min(9))));
    if m.decimal_comma {
        nf.set("RD", Obj::text(","));
    }
    Obj::Array(vec![Obj::Dict(nf)])
}

/// Write `/Measure` and `/IT` for the scale of `a` (or remove them).
pub(crate) fn write_measure(d: &mut Dict, a: &Annotation, unit: f64) {
    match &a.measure {
        Some(m) => {
            let c = m.factor * unit;
            let md = Dict::new()
                .with("Type", Obj::name("Measure"))
                .with("Subtype", Obj::name("RL"))
                .with("R", Obj::text(&m.ratio))
                .with("X", number_format(&m.unit, c, m))
                .with("D", number_format(&m.unit, 1.0, m))
                .with("A", number_format(&format!("{}²", m.unit), 1.0, m));
            d.set("Measure", Obj::Dict(md));
            let it = match a.subtype {
                Subtype::Line => "LineDimension",
                Subtype::PolyLine => "PolyLineDimension",
                _ => "PolygonDimension",
            };
            d.set("IT", Obj::name(it));
        }
        None => {
            d.remove("Measure");
            if d.name("IT").is_some_and(|n| n.ends_with(b"Dimension")) {
                d.remove("IT");
            }
        }
    }
}

/// What to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShapeKind {
    /// A line (an arrow with arrow endings).
    Line,
    Square,
    Circle,
    Polygon,
    PolyLine,
    /// A polygon with a cloudy border.
    Cloud,
}

/// A new drawing annotation ([`EditSession::add_shape`]); page space.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeSpec {
    pub page: usize,
    pub kind: ShapeKind,
    /// Line: start and end. Square, circle: two opposite corners of the
    /// border's centre line. Polygon, polyline, cloud: the vertices.
    pub points: Vec<Point>,
    pub color: [f32; 3],
    pub interior: Option<[f32; 3]>,
    pub opacity: f32,
    pub border: Border,
    pub endings: [LineEnding; 2],
    pub leader: Leader,
    /// Line caption (`/Cap`): the contents shown with the line.
    pub caption: bool,
    pub caption_top: bool,
    pub contents: String,
    /// Measure with this scale (lines, polylines, polygons): the value is
    /// the contents, shown with the shape.
    pub measure: Option<MeasureScale>,
}

impl ShapeSpec {
    pub fn new(page: usize, kind: ShapeKind, points: Vec<Point>, color: [f32; 3]) -> Self {
        let border = if kind == ShapeKind::Cloud { Border::cloudy(1.0, 1.0) } else { Border::solid(1.0) };
        ShapeSpec {
            page,
            kind,
            points,
            color,
            interior: None,
            opacity: 1.0,
            border,
            endings: [LineEnding::None; 2],
            leader: Leader::default(),
            caption: false,
            caption_top: false,
            contents: String::new(),
            measure: None,
        }
    }

    pub fn line(page: usize, a: Point, b: Point, color: [f32; 3]) -> Self {
        Self::new(page, ShapeKind::Line, vec![a, b], color)
    }

    /// A line with an open arrow at its end.
    pub fn arrow(page: usize, a: Point, b: Point, color: [f32; 3]) -> Self {
        let mut s = Self::line(page, a, b, color);
        s.endings = [LineEnding::None, LineEnding::OpenArrow];
        s
    }

    pub fn rect(page: usize, r: Rect, color: [f32; 3]) -> Self {
        Self::new(page, ShapeKind::Square, vec![Point::new(r.x0, r.y0), Point::new(r.x1, r.y1)], color)
    }

    pub fn ellipse(page: usize, r: Rect, color: [f32; 3]) -> Self {
        Self::new(page, ShapeKind::Circle, vec![Point::new(r.x0, r.y0), Point::new(r.x1, r.y1)], color)
    }

    pub fn polygon(page: usize, points: Vec<Point>, color: [f32; 3]) -> Self {
        Self::new(page, ShapeKind::Polygon, points, color)
    }

    pub fn polyline(page: usize, points: Vec<Point>, color: [f32; 3]) -> Self {
        Self::new(page, ShapeKind::PolyLine, points, color)
    }

    pub fn cloud(page: usize, points: Vec<Point>, color: [f32; 3]) -> Self {
        Self::new(page, ShapeKind::Cloud, points, color)
    }

    /// The same, measured with `scale` (a dimension line shows its value
    /// as its caption).
    pub fn measured(mut self, scale: MeasureScale) -> Self {
        if self.kind == ShapeKind::Line {
            self.caption = true;
            if self.endings == [LineEnding::None; 2] {
                self.endings = [LineEnding::OpenArrow, LineEnding::OpenArrow];
            }
        }
        self.measure = Some(scale);
        self
    }
}

/// A caret (text to insert) as the page shows it: the insertion point on
/// the baseline, the height of the text.
#[derive(Debug, Clone, PartialEq)]
pub struct CaretSpec {
    pub at: Point,
    pub size: f64,
    pub color: [f32; 3],
    /// The text to insert (the comment).
    pub contents: String,
}

impl EditSession {
    /// Add a drawn annotation into `/Annots`, draw its appearance.
    pub(crate) fn insert_and_draw(&mut self, page: usize, d: Dict) -> Result<Id, String> {
        let id = self.add(Obj::Dict(d));
        let mut annots = self.page_annots(page);
        annots.push(Obj::reference(id));
        self.set_page_annots(page, annots);
        self.redraw(page, id)?;
        Ok(id)
    }

    /// Draw the appearance of annotation `id` again from its properties.
    pub fn redraw(&mut self, page: usize, id: Id) -> Result<(), String> {
        let geo = *self.page_count_check(page)?;
        let a = self.annotation(page, id).ok_or("the annotation is missing")?;
        let a = if a.measure.is_some() { remeasure(&a) } else { a };
        let built = self.build_appearance(&a, &geo)?;
        let mut d = self.get_dict(id).ok_or("the annotation is missing")?;
        if a.measure.is_some() {
            d.set("Contents", Obj::text(&a.contents));
        }
        self.set_appearance(&mut d, built);
        self.put(id, Obj::Dict(d));
        self.touch(page);
        Ok(())
    }

    /// A line, arrow, square, circle, polygon, polyline or cloud (and their
    /// measurement variants).
    pub fn add_shape(&mut self, spec: &ShapeSpec) -> Result<Id, String> {
        self.check_annotate()?;
        let geo = *self.page_count_check(spec.page)?;
        let unit = geo.unit;
        let need = match spec.kind {
            ShapeKind::Line | ShapeKind::Square | ShapeKind::Circle | ShapeKind::PolyLine => 2,
            ShapeKind::Polygon | ShapeKind::Cloud => 3,
        };
        if spec.points.len() < need {
            return Err("not enough points".into());
        }
        let user: Vec<Point> = spec.points.iter().map(|&p| geo.to_user(p)).collect();
        let subtype = match spec.kind {
            ShapeKind::Line => "Line",
            ShapeKind::Square => "Square",
            ShapeKind::Circle => "Circle",
            ShapeKind::Polygon | ShapeKind::Cloud => "Polygon",
            ShapeKind::PolyLine => "PolyLine",
        };
        let rect = bbox_of(user.iter().copied()).unwrap_or_default();
        let mut d = self.annot_base(spec.page, subtype, rect, spec.color);
        let flat = |v: &[Point]| Obj::nums(&v.iter().flat_map(|p| [p.x, p.y]).collect::<Vec<_>>());
        let mut border = spec.border.clone();
        if spec.kind == ShapeKind::Cloud && border.cloudy.is_none() {
            border.cloudy = Some(1.0);
        }
        write_border(&mut d, &border, unit);
        if let Some(ic) = spec.interior {
            d.set("IC", color_obj(Some(ic)));
        }
        if spec.opacity < 1.0 {
            d.set("CA", Obj::num((spec.opacity.clamp(0.0, 1.0) as f64 * 1000.0).round() / 1000.0));
        }
        match spec.kind {
            ShapeKind::Line => {
                d.set("L", flat(&user[..2]));
                d.set("LE", Obj::Array(spec.endings.iter().map(|e| Obj::name(e.name())).collect()));
                if spec.leader != Leader::default() {
                    d.set("LL", Obj::num(spec.leader.length / unit));
                    d.set("LLE", Obj::num(spec.leader.extension / unit));
                    d.set("LLO", Obj::num(spec.leader.offset / unit));
                }
                if spec.caption {
                    d.set("Cap", Obj::Bool(true));
                    d.set("CP", Obj::name(if spec.caption_top { "Top" } else { "Inline" }));
                }
                if spec.endings.iter().any(|e| matches!(e, LineEnding::OpenArrow | LineEnding::ClosedArrow)) && spec.measure.is_none() {
                    d.set("IT", Obj::name("LineArrow"));
                }
            }
            ShapeKind::Square | ShapeKind::Circle => {
                // /Rect and /RD come with the appearance; the corners give
                // the border's centre line.
                let r = Rect::from_points(user[0], user[1]);
                d.set("Rect", Obj::nums(&[r.x0, r.y0, r.x1, r.y1]));
                let h = border.width / unit * 0.5;
                if border.cloudy.is_none() {
                    // Read back as the rectangle less half the width.
                    let o = r.inflate(h, h);
                    d.set("Rect", Obj::nums(&[o.x0, o.y0, o.x1, o.y1]));
                }
            }
            ShapeKind::Polygon | ShapeKind::Cloud => d.set("Vertices", flat(&user)),
            ShapeKind::PolyLine => {
                d.set("Vertices", flat(&user));
                d.set("LE", Obj::Array(spec.endings.iter().map(|e| Obj::name(e.name())).collect()));
            }
        }
        if !spec.contents.is_empty() {
            d.set("Contents", Obj::text(&crate::font::nfc(&spec.contents)));
        }
        let probe = Annotation {
            subtype: Subtype::from_name(subtype),
            measure: spec.measure.clone(),
            ..dummy_annotation()
        };
        if spec.measure.is_some() {
            write_measure(&mut d, &probe, unit);
        }
        self.insert_and_draw(spec.page, d)
    }

    /// A squiggly underline of the text covered by `rects` (page space).
    pub fn add_squiggly(&mut self, page: usize, rects: &[Rect], color: [f32; 3]) -> Result<Id, String> {
        self.add_squiggly_with_opacity(page, rects, color, 1.0)
    }

    /// [`EditSession::add_squiggly`] with an opacity (`/CA`, 0..1) given at
    /// creation.
    pub fn add_squiggly_with_opacity(&mut self, page: usize, rects: &[Rect], color: [f32; 3], opacity: f32) -> Result<Id, String> {
        let opacity = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 };
        self.check_annotate()?;
        let geo = *self.page_count_check(page)?;
        let rects: Vec<Rect> = rects.iter().copied().filter(|r| r.width() > 0.0 && r.height() > 0.0).collect();
        if rects.is_empty() {
            return Err("nothing selected".into());
        }
        let to_user = geo.to_page.inverse();
        let quads: Vec<Point> = rects
            .iter()
            .flat_map(|r| {
                [
                    to_user * Point::new(r.x0, r.y0),
                    to_user * Point::new(r.x1, r.y0),
                    to_user * Point::new(r.x0, r.y1),
                    to_user * Point::new(r.x1, r.y1),
                ]
            })
            .collect();
        let rect = bbox_of(quads.iter().copied()).unwrap_or_default();
        let mut d = self.annot_base(page, "Squiggly", rect, color);
        d.set("QuadPoints", Obj::nums(&quads.iter().flat_map(|p| [p.x, p.y]).collect::<Vec<_>>()));
        if opacity < 1.0 {
            d.set("CA", Obj::num((opacity as f64 * 1000.0).round() / 1000.0));
        }
        self.insert_and_draw(page, d)
    }

    /// A caret at `spec.at` (page space) with the text to insert as its
    /// contents, and its popup.
    pub fn add_caret(&mut self, page: usize, spec: &CaretSpec) -> Result<Id, String> {
        self.check_annotate()?;
        let id = self.caret(page, spec, None)?;
        Ok(id)
    }

    fn caret(&mut self, page: usize, spec: &CaretSpec, intent: Option<&str>) -> Result<Id, String> {
        let geo = *self.page_count_check(page)?;
        let size = spec.size.max(4.0);
        let (w, h) = (size * 0.6, size * 0.55);
        // The box as shown: centred on the insertion point, its bottom a
        // little below the baseline.
        let shown = Rect::new(spec.at.x - w * 0.5, spec.at.y - h + size * 0.15, spec.at.x + w * 0.5, spec.at.y + size * 0.15);
        let r = geo.to_page.inverse().transform_rect_bbox(shown);
        let mut d = self.annot_base(page, "Caret", r, spec.color);
        d.set("RD", Obj::nums(&[0.0; 4]));
        d.set("Sy", Obj::name("None"));
        if !spec.contents.is_empty() {
            d.set("Contents", Obj::text(&crate::font::nfc(&spec.contents)));
        }
        if let Some(it) = intent {
            d.set("IT", Obj::name(it));
        }
        let id = self.insert_and_draw(page, d)?;
        let at = Point::new(shown.x1 + 4.0, shown.y0);
        self.add_popup(page, id, at)?;
        Ok(id)
    }

    /// Replacement text: the text covered by `strike` (page space) struck
    /// out and a caret after it with `caret.contents`, the two grouped
    /// (the strike-out is `/IRT` the caret with `/RT /Group`). The caret's
    /// id (it carries the comment), and the strike-out's.
    pub fn add_replacement(&mut self, page: usize, strike: &[Rect], caret: &CaretSpec) -> Result<(Id, Id), String> {
        self.check_annotate()?;
        let c = self.caret(page, caret, Some("Replace"))?;
        let s = self.add_markup(page, crate::annot::Markup::StrikeOut, strike, caret.color)?;
        let mut d = self.get_dict(s).ok_or("the strike-out is missing")?;
        d.set("IRT", Obj::reference(c));
        d.set("RT", Obj::name("Group"));
        d.set("IT", Obj::name("StrikeOutTextEdit"));
        self.put(s, Obj::Dict(d));
        Ok((c, s))
    }
}

/// An empty annotation (for building values in code).
pub(crate) fn dummy_annotation() -> Annotation {
    Annotation {
        id: (0, 0),
        page: 0,
        index: 0,
        subtype: Subtype::Other,
        subtype_name: String::new(),
        intent: None,
        rect: Rect::ZERO,
        shape: Shape::Rect,
        callout: Vec::new(),
        rotation: 0.0,
        color: None,
        interior: None,
        opacity: 1.0,
        border: Border::default(),
        endings: [LineEnding::None; 2],
        leader: Leader::default(),
        caption: false,
        caption_top: false,
        text: None,
        author: String::new(),
        subject: String::new(),
        contents: String::new(),
        rich_text: None,
        name: String::new(),
        modified: String::new(),
        created: String::new(),
        flags: 0,
        icon: None,
        in_reply_to: None,
        reply_type: None,
        state_model: None,
        state: None,
        popup: None,
        measure: None,
        redact: None,
        link: None,
        link_style: None,
        stamp: None,
        regenerable: false,
    }
}

// ------------------------------------------------------------ appearances

/// The stroke set-up: colour, width, dash, joins.
fn stroke_setup(p: &mut Pen, a: &Annotation, w: f64, unit: f64) {
    if let Some(c) = a.color {
        p.rgb(c, true);
    }
    if let Some(ic) = a.interior {
        p.rgb(ic, false);
    }
    p.width(w);
    let dash = a.border.pattern(1.0 / unit);
    if !dash.is_empty() {
        p.dash(&dash);
    }
}

pub(crate) fn ap_text_markup(a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let Shape::Quads(qs) = &a.shape else { return Err("no quadrilaterals".into()) };
    let quads: Vec<[Point; 4]> = qs.iter().map(|q| q.map(|p| geo.to_user(p))).collect();
    let color = a.color.unwrap_or([1.0, 0.86, 0.2]);
    let mut p = Pen::new();
    let mut grow = 0.0f64;
    match a.subtype {
        Subtype::Highlight => {
            p.rgb(color, false);
            for q in &quads {
                let [ul, ur, ll, lr] = *q;
                p.move_to(ll).line_to(lr).line_to(ur).line_to(ul).close();
            }
            p.fill();
        }
        Subtype::Underline | Subtype::StrikeOut => {
            p.rgb(color, true);
            for q in &quads {
                let [ul, ur, ll, lr] = *q;
                let h = (ul - ll).hypot();
                let w = (h / 14.0).max(0.6);
                grow = grow.max(w);
                let f = if a.subtype == Subtype::Underline { 0.06 + w / h.max(1e-6) * 0.5 } else { 0.5 };
                p.width(w).move_to(ll + (ul - ll) * f).line_to(lr + (ur - lr) * f).stroke();
            }
        }
        Subtype::Squiggly => {
            p.rgb(color, true).cap_join(1, 1);
            for q in &quads {
                let [ul, ur, ll, lr] = *q;
                let h = (ul - ll).hypot().max(1e-6);
                let w = (h / 18.0).max(0.5);
                let amp = (h * 0.05).max(0.6);
                let period = (h * 0.28).max(2.0);
                grow = grow.max(amp + w);
                let f = (amp + w) / h + 0.02;
                p.width(w);
                draw::wavy(&mut p, ll + (ul - ll) * f, lr + (ur - lr) * f, amp, period);
            }
        }
        _ => return Err("not text markup".into()),
    }
    let rect = bbox_of(quads.iter().flatten().copied()).unwrap_or_default().inflate(grow + 0.5, grow + 0.5);
    let mut b = Built::new(p.s, rect, rect, a.opacity);
    b.multiply = a.subtype == Subtype::Highlight;
    Ok(b)
}

/// The frame of a box as the page shows it: local coordinates (x right, y
/// up, as shown, `w` x `h` user units) to user space.
pub(crate) fn shown_frame(geo: &PageGeo, user: Rect) -> (Affine, f64, f64) {
    let r = page_rotation(geo);
    let odd = ((r / 90.0).round() as i64).rem_euclid(2) == 1;
    let (w, h) = if odd { (user.height(), user.width()) } else { (user.width(), user.height()) };
    let rot = Affine::rotate(r.to_radians());
    let tb = rot.transform_rect_bbox(Rect::new(0.0, 0.0, w, h));
    (Affine::translate((user.x0 - tb.x0, user.y0 - tb.y0)) * rot, w, h)
}

pub(crate) fn ap_caret(a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let Shape::Box { inner } = &a.shape else { return Err("no box".into()) };
    let user = geo.to_page.inverse().transform_rect_bbox(*inner);
    let (m, w, h) = shown_frame(geo, user);
    let mut p = Pen::new();
    p.rgb(a.color.unwrap_or([0.0, 0.0, 1.0]), false).cm(m);
    p.move_to(Point::new(0.0, 0.0))
        .curve_to(Point::new(w * 0.3, h * 0.1), Point::new(w * 0.45, h * 0.6), Point::new(w * 0.5, h))
        .curve_to(Point::new(w * 0.55, h * 0.6), Point::new(w * 0.7, h * 0.1), Point::new(w, 0.0))
        .close()
        .fill();
    let mut b = Built::new(p.s, user, user, a.opacity);
    b.rd = Some([0.0; 4]);
    Ok(b)
}

/// Text drawn in an appearance: a font for `texts` and its resources.
pub(crate) struct TextFont {
    pub enc: Encoder,
}

impl TextFont {
    pub fn new(texts: &[&str], std: StdFont) -> Self {
        TextFont { enc: Encoder::for_texts(texts, std, None) }
    }

    /// `BT ... ET` showing `s` at `m` (text space to the drawing's space),
    /// `size` units, in `color`.
    pub fn show(&mut self, p: &mut Pen, s: &str, m: Affine, size: f64, color: [f32; 3]) {
        let line = crate::font::visual_order(s);
        let shown = self.enc.encode(&line);
        p.raw("BT\n").rgb(color, false).raw("/F1 ").n(size).raw("Tf\n");
        for c in m.as_coeffs() {
            p.n(c);
        }
        p.raw("Tm\n");
        self.enc.show(&mut p.s, &shown);
        p.raw("ET\n");
    }

    /// Width of `s` at `size`.
    pub fn width(&self, s: &str, size: f64) -> f64 {
        self.enc.measure(&crate::font::visual_order(s)) * size / 1000.0
    }

    /// Ascent and descent (positive) at `size`.
    pub fn metrics(&self, size: f64) -> (f64, f64) {
        let (a, d) = self.enc.metrics();
        (a * size / 1000.0, d * size / 1000.0)
    }

    /// Resources with the font as `/F1` (its objects added to `s`).
    pub fn resources(&self, s: &mut EditSession) -> Dict {
        let font = self.enc.resource(&mut |o| s.add(o));
        Dict::new().with("Font", Obj::Dict(Dict::new().with("F1", font)))
    }
}

/// Whether a direction (user space) reads upside down as the page shows it.
fn reads_backwards(geo: &PageGeo, dir: Vec2) -> bool {
    let c = geo.to_page.as_coeffs();
    let shown_x = c[0] * dir.x + c[2] * dir.y;
    shown_x < -1e-9 || shown_x.abs() <= 1e-9 && (c[1] * dir.x + c[3] * dir.y) > 0.0
}

pub(crate) fn ap_line(s: &mut EditSession, a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let Shape::Line { start, end } = a.shape else { return Err("no line".into()) };
    let unit = geo.unit;
    let (pa, pb) = (geo.to_user(start), geo.to_user(end));
    let w = a.border.width / unit;
    let d = pb - pa;
    let len = d.hypot();
    let dir = if len > 1e-9 { d / len } else { Vec2::new(1.0, 0.0) };
    // Leader lines: clockwise from start -> end in user space.
    let cw = Vec2::new(dir.y, -dir.x);
    let ll = a.leader.length / unit;
    let (la, lb) = (pa + cw * ll, pb + cw * ll);
    let mut p = Pen::new();
    p.cap_join(0, 0);
    stroke_setup(&mut p, a, w, unit);
    let mut extent: Vec<Point> = vec![pa, pb, la, lb];
    if ll != 0.0 {
        let sign = ll.signum();
        let off = a.leader.offset / unit * sign;
        let ext = a.leader.extension / unit * sign;
        for base in [pa, pb] {
            let from = base + cw * off;
            let to = base + cw * (ll + ext);
            p.move_to(from).line_to(to).stroke();
            extent.extend([from, to]);
        }
    }
    // The caption: the contents, along the line, read the right way up.
    let caption = a.caption && !a.contents.trim().is_empty();
    let mut gap: Option<(f64, f64)> = None;
    let mut text_ops = Pen::new();
    let mut resources = Dict::new();
    if caption {
        let size = a.text.map_or(9.0, |t| t.size).max(4.0) / unit;
        let mut font = TextFont::new(&[a.contents.as_str()], StdFont::default());
        let tw = font.width(&a.contents, size);
        let (asc, desc) = font.metrics(size);
        let back = reads_backwards(geo, dir);
        let tdir = if back { -dir } else { dir };
        let up = Vec2::new(-tdir.y, tdir.x);
        let mid = la.midpoint(lb);
        let base = if a.caption_top {
            mid + up * (w * 0.5 + 1.5 + desc)
        } else {
            gap = Some((len * 0.5 - tw * 0.5 - 2.0, len * 0.5 + tw * 0.5 + 2.0));
            mid - up * ((asc - desc) * 0.5)
        };
        let origin = base - tdir * (tw * 0.5);
        let m = Affine::new([tdir.x, tdir.y, -tdir.y, tdir.x, origin.x, origin.y]);
        font.show(&mut text_ops, &a.contents, m, size, a.color.unwrap_or([0.0; 3]));
        for corner in [Point::new(0.0, -desc), Point::new(tw, -desc), Point::new(tw, asc), Point::new(0.0, asc)] {
            extent.push(m * corner);
        }
        resources = font.resources(s);
    }
    match gap {
        Some((g0, g1)) if g0 > 0.0 && g1 < len => {
            p.move_to(la).line_to(la + dir * g0).stroke();
            p.move_to(la + dir * g1).line_to(lb).stroke();
        }
        _ => {
            p.move_to(la).line_to(lb).stroke();
        }
    }
    // Endings: solid lines even for a dashed line.
    if !a.border.pattern(1.0).is_empty() {
        p.dash(&[]);
    }
    let fill = a.interior.is_some();
    for (kind, tip, out) in [(a.endings[0], la, -dir), (a.endings[1], lb, dir)] {
        draw::ending(&mut p, kind, tip, out, w, fill && kind.is_closed());
        extent.extend(draw::ending_points(kind, tip, out, w));
    }
    p.raw(&text_ops.s);
    let rect = bbox_of(extent).unwrap_or_default().inflate(w + 1.0, w + 1.0);
    let mut b = Built::new(p.s, rect, rect, a.opacity);
    b.resources = resources;
    Ok(b)
}

pub(crate) fn ap_square_circle(a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let Shape::Box { inner } = &a.shape else { return Err("no box".into()) };
    let unit = geo.unit;
    let user = geo.to_page.inverse().transform_rect_bbox(*inner);
    let w = a.border.width / unit;
    let mut p = Pen::new();
    p.cap_join(0, 0);
    stroke_setup(&mut p, a, w, unit);
    let stroke = a.color.is_some() && w > 0.0;
    let fill = a.interior.is_some();
    let margin = match a.border.cloudy {
        Some(i) => {
            if a.subtype == Subtype::Square {
                let poly = [Point::new(user.x0, user.y0), Point::new(user.x1, user.y0), Point::new(user.x1, user.y1), Point::new(user.x0, user.y1)];
                draw::cloud_polygon(&mut p, &poly, i, w);
            } else {
                draw::cloud_ellipse(&mut p, user, i, w);
            }
            p.paint(fill, stroke);
            draw::cloud_reach(i, w) + 0.5
        }
        None => {
            if a.subtype == Subtype::Square {
                p.rect(user);
            } else {
                p.ellipse(user);
            }
            p.paint(fill, stroke);
            w * 0.5
        }
    };
    let rect = user.inflate(margin, margin);
    let mut b = Built::new(p.s, rect, rect, a.opacity);
    b.rd = Some(if a.border.cloudy.is_some() { [margin; 4] } else { [0.0; 4] });
    Ok(b)
}

pub(crate) fn ap_poly(s: &mut EditSession, a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let Shape::Path { points, closed } = &a.shape else { return Err("no vertices".into()) };
    let unit = geo.unit;
    let pts: Vec<Point> = points.iter().map(|&p| geo.to_user(p)).collect();
    let w = a.border.width / unit;
    let mut p = Pen::new();
    p.cap_join(0, 1);
    stroke_setup(&mut p, a, w, unit);
    let stroke = a.color.is_some() && w > 0.0;
    let fill = *closed && a.interior.is_some();
    let mut extent: Vec<Point> = pts.clone();
    let mut margin = w * 0.5 + 0.5;
    match (closed, a.border.cloudy) {
        (true, Some(i)) => {
            draw::cloud_polygon(&mut p, &pts, i, w);
            p.paint(fill, stroke);
            margin = draw::cloud_reach(i, w) + 0.5;
        }
        _ => {
            p.polyline(&pts, *closed).paint(fill, stroke);
        }
    }
    if !*closed && pts.len() >= 2 {
        if !a.border.pattern(1.0).is_empty() {
            p.dash(&[]);
        }
        let n = pts.len();
        let first = pts[0] - pts[1];
        let last = pts[n - 1] - pts[n - 2];
        let unit_of = |v: Vec2| if v.hypot() > 1e-9 { v / v.hypot() } else { Vec2::new(1.0, 0.0) };
        let ic = a.interior.is_some();
        for (kind, tip, out) in [(a.endings[0], pts[0], unit_of(first)), (a.endings[1], pts[n - 1], unit_of(last))] {
            draw::ending(&mut p, kind, tip, out, w, ic && kind.is_closed());
            extent.extend(draw::ending_points(kind, tip, out, w));
        }
    }
    let mut resources = Dict::new();
    if a.measure.is_some() && !a.contents.is_empty() {
        // The value, upright as shown: inside a polygon (at its centre),
        // after the last vertex of a polyline.
        let size = a.text.map_or(9.0, |t| t.size).max(4.0) / unit;
        let mut font = TextFont::new(&[a.contents.as_str()], StdFont::default());
        let tw = font.width(&a.contents, size);
        let (asc, desc) = font.metrics(size);
        let r = page_rotation(geo).to_radians();
        let (sn, cs) = r.sin_cos();
        let anchor = if *closed {
            let c = bbox_of(pts.iter().copied()).unwrap_or_default().center();
            c - Vec2::new(cs, sn) * (tw * 0.5) - Vec2::new(-sn, cs) * ((asc - desc) * 0.5)
        } else {
            pts[pts.len() - 1] + Vec2::new(cs, sn) * (w + 2.0)
        };
        let m = Affine::new([cs, sn, -sn, cs, anchor.x, anchor.y]);
        font.show(&mut p, &a.contents, m, size, a.color.unwrap_or([0.0; 3]));
        for corner in [Point::new(0.0, -desc), Point::new(tw, -desc), Point::new(tw, asc), Point::new(0.0, asc)] {
            extent.push(m * corner);
        }
        resources = font.resources(s);
    }
    let rect = bbox_of(extent).unwrap_or_default().inflate(margin + w, margin + w);
    let mut b = Built::new(p.s, rect, rect, a.opacity);
    b.resources = resources;
    Ok(b)
}

pub(crate) fn ap_ink(a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let Shape::Ink(strokes) = &a.shape else { return Err("no strokes".into()) };
    let strokes: Vec<Vec<Point>> = strokes.iter().map(|s| s.iter().map(|&p| geo.to_user(p)).collect()).collect();
    let w = a.border.width / geo.unit;
    let mut p = Pen::new();
    p.rgb(a.color.unwrap_or([0.0, 0.0, 1.0]), true).width(w).cap_join(1, 1);
    for s in &strokes {
        p.polyline(s, false).stroke();
    }
    let rect = bbox_of(strokes.iter().flatten().copied()).unwrap_or_default().inflate(w, w);
    Ok(Built::new(p.s, rect, rect, a.opacity))
}
