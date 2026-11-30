//! Redaction marks (the authoring side): `/Redact` annotations over
//! quadrilaterals with the outlined preview appearance (`/AP /N`) and the
//! overlay shown after the redaction is applied (`/RO`: fill `/IC`,
//! `/OverlayText` in `/DA`, `/Repeat`). The regions per page are given in
//! user space for the step that removes the content (`pdfrust-edit`).

use pdfrust_core::kurbo::{Affine, Point, Rect};

use crate::draw::{self, Pen};
use crate::model::{bbox_of, color_obj, Align, Annotation, Built, Rd, Shape, Subtype, TextStyle};
use crate::obj::{Dict, Id, Obj};
use crate::session::{EditSession, PageGeo};
use crate::shapes::TextFont;

/// How a redaction looks.
#[derive(Debug, Clone, PartialEq)]
pub struct RedactStyle {
    /// The outline of the mark (`/C`).
    pub outline: [f32; 3],
    /// The fill once applied (`/IC`; `None`: nothing, the area is left blank).
    pub interior: Option<[f32; 3]>,
    /// Text shown over the area once applied.
    pub overlay_text: String,
    /// Repeat the text to fill the area.
    pub repeat: bool,
    /// Font, size, colour and alignment of the overlay text.
    pub text: TextStyle,
}

impl Default for RedactStyle {
    fn default() -> Self {
        RedactStyle {
            outline: [0.9, 0.1, 0.1],
            interior: Some([0.0, 0.0, 0.0]),
            overlay_text: String::new(),
            repeat: false,
            text: TextStyle { size: 10.0, color: [1.0, 1.0, 1.0], ..Default::default() },
        }
    }
}

/// A region to redact, for the step that applies redactions (user space).
#[derive(Debug, Clone, PartialEq)]
pub struct RedactRegion {
    pub id: Id,
    pub page: usize,
    /// Quadrilaterals (upper left, upper right, lower left, lower right);
    /// without `/QuadPoints`, the rectangle's corners.
    pub quads: Vec<[Point; 4]>,
    /// The bounding box (`/Rect`).
    pub rect: Rect,
    pub interior: Option<[f32; 3]>,
    pub overlay_text: String,
    pub repeat: bool,
    /// Overlay font size (user space units) and colour, alignment.
    pub font_size: f64,
    pub text_color: [f32; 3],
    pub align: Align,
    /// The `/RO` form drawn in place of the content once applied, if any.
    pub overlay_form: Option<Id>,
}

pub(crate) fn read_style(r: &Rd<'_>, unit: f64) -> RedactStyle {
    let mut t = TextStyle { size: 10.0, color: [1.0, 1.0, 1.0], ..Default::default() };
    if let Some(da) = r.text("DA") {
        let (_, size, fill, _) = crate::model::parse_da(&da);
        if size > 0.0 {
            t.size = size * unit;
        }
        if let Some(f) = fill {
            t.color = f;
        }
    }
    t.align = Align::from_q(r.f("Q").unwrap_or(0.0) as i64);
    RedactStyle {
        outline: r.color("C").unwrap_or([0.9, 0.1, 0.1]),
        interior: r.color("IC"),
        overlay_text: r.text("OverlayText").unwrap_or_default(),
        repeat: r.obj("Repeat") == Some(Obj::Bool(true)),
        text: t,
    }
}

pub(crate) fn write_style(d: &mut Dict, a: &Annotation, unit: f64) {
    let Some(s) = &a.redact else { return };
    d.set("C", color_obj(Some(s.outline)));
    match s.interior {
        Some(c) => d.set("IC", color_obj(Some(c))),
        None => {
            d.remove("IC");
        }
    }
    if s.overlay_text.is_empty() {
        d.remove("OverlayText");
    } else {
        d.set("OverlayText", Obj::text(&crate::font::nfc(&s.overlay_text)));
    }
    d.set("Repeat", Obj::Bool(s.repeat));
    let c = s.text.color;
    d.set(
        "DA",
        Obj::text(&format!(
            "{} {} {} rg /Helv {} Tf",
            draw::fmt_num(c[0] as f64),
            draw::fmt_num(c[1] as f64),
            draw::fmt_num(c[2] as f64),
            draw::fmt_num(s.text.size / unit)
        )),
    );
    d.set("Q", Obj::Int(s.text.align.q()));
}

fn quads_user(a: &Annotation, geo: &PageGeo) -> Vec<[Point; 4]> {
    match &a.shape {
        Shape::Quads(q) => q.iter().map(|q| q.map(|p| geo.to_user(p))).collect(),
        Shape::Box { inner } => {
            let r = geo.to_page.inverse().transform_rect_bbox(*inner);
            vec![[Point::new(r.x0, r.y1), Point::new(r.x1, r.y1), Point::new(r.x0, r.y0), Point::new(r.x1, r.y0)]]
        }
        _ => Vec::new(),
    }
}

pub(crate) fn ap_redact(s: &mut EditSession, a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let style = a.redact.clone().unwrap_or_default();
    let quads = quads_user(a, geo);
    if quads.is_empty() {
        return Err("nothing to redact".into());
    }
    let rect = bbox_of(quads.iter().flatten().copied()).unwrap_or_default().inflate(1.0, 1.0);
    // The preview: each area outlined.
    let mut p = Pen::new();
    p.rgb(style.outline, true).width(1.0 / geo.unit).cap_join(0, 0);
    for q in &quads {
        let [ul, ur, ll, lr] = *q;
        p.move_to(ll).line_to(lr).line_to(ur).line_to(ul).close().stroke();
    }
    // The overlay once applied (/RO): fill, then the text.
    let mut o = Pen::new();
    if let Some(ic) = style.interior {
        o.rgb(ic, false);
        for q in &quads {
            let [ul, ur, ll, lr] = *q;
            o.move_to(ll).line_to(lr).line_to(ur).line_to(ul).close();
        }
        o.fill();
    }
    let mut ro_res = Dict::new();
    if !style.overlay_text.is_empty() {
        let text = crate::font::nfc(&style.overlay_text);
        let mut font = TextFont::new(&[text.as_str()], style.text.std_font());
        let size = style.text.size / geo.unit;
        let (asc, desc) = font.metrics(size);
        for q in &quads {
            let r = bbox_of(q.iter().copied()).unwrap_or_default();
            let tw = font.width(&text, size).max(1e-6);
            o.save().rect(r).raw("W n\n");
            let lh = (asc + desc) * 1.1;
            let mut y = r.y1 - asc - 0.5;
            loop {
                let line = if style.repeat {
                    let n = ((r.width() / (tw + size * 0.3)).floor() as usize).max(1);
                    vec![text.as_str(); n].join(" ")
                } else {
                    text.clone()
                };
                let lw = font.width(&line, size);
                let x = match style.text.align {
                    Align::Left => r.x0 + 0.5,
                    Align::Center => r.x0 + (r.width() - lw) * 0.5,
                    Align::Right => r.x1 - lw - 0.5,
                };
                // One line centred vertically unless repeated.
                let y_line = if style.repeat { y } else { r.y0 + (r.height() - (asc - desc)) * 0.5 };
                font.show(&mut o, &line, Affine::translate((x, y_line)), size, style.text.color);
                y -= lh;
                if !style.repeat || y < r.y0 - desc {
                    break;
                }
            }
            o.restore();
        }
        ro_res = font.resources(s);
    }
    // The overlay form replaces any made before by this session.
    if let Some(old) = s.get_dict(a.id).and_then(|d| d.get("RO").and_then(Obj::as_ref_id)) {
        s.drop_replaced(&[old], &[]);
    }
    let ro = crate::font::flate_stream(
        Dict::new()
            .with("Type", Obj::name("XObject"))
            .with("Subtype", Obj::name("Form"))
            .with("BBox", Obj::nums(&[rect.x0, rect.y0, rect.x1, rect.y1]))
            .with("Resources", Obj::Dict(ro_res)),
        o.s.as_bytes(),
    );
    let ro_id = s.add(ro);
    let mut b = Built::new(p.s, rect, rect, a.opacity);
    b.extra.push(("RO".into(), Obj::reference(ro_id)));
    Ok(b)
}

impl EditSession {
    /// Mark the areas `quads` (page space: upper left, upper right, lower
    /// left, lower right as shown) for redaction.
    pub fn add_redaction(&mut self, page: usize, quads: &[[Point; 4]], style: &RedactStyle) -> Result<Id, String> {
        self.check_annotate()?;
        let geo = *self.page_count_check(page)?;
        if quads.is_empty() {
            return Err("nothing selected".into());
        }
        let user: Vec<Point> = quads.iter().flatten().map(|&p| geo.to_user(p)).collect();
        let rect = bbox_of(user.iter().copied()).unwrap_or_default();
        let mut d = self.annot_base(page, "Redact", rect, style.outline);
        d.set("QuadPoints", Obj::nums(&user.iter().flat_map(|p| [p.x, p.y]).collect::<Vec<_>>()));
        let mut probe = crate::shapes::dummy_annotation();
        probe.redact = Some(style.clone());
        write_style(&mut d, &probe, geo.unit);
        self.insert_and_draw(page, d)
    }

    /// Redaction marks over search results or a text selection: one
    /// rectangle per line (page space).
    pub fn add_redaction_rects(&mut self, page: usize, rects: &[Rect], style: &RedactStyle) -> Result<Id, String> {
        let quads: Vec<[Point; 4]> = rects
            .iter()
            .filter(|r| r.width() > 0.0 && r.height() > 0.0)
            .map(|r| [Point::new(r.x0, r.y0), Point::new(r.x1, r.y0), Point::new(r.x0, r.y1), Point::new(r.x1, r.y1)])
            .collect();
        self.add_redaction(page, &quads, style)
    }

    /// The redaction marks of `page`, user space (for applying them).
    pub fn redaction_regions(&self, page: usize) -> Vec<RedactRegion> {
        let Some(geo) = self.page(page).copied() else { return Vec::new() };
        self.list_annotations(page)
            .into_iter()
            .filter(|a| a.subtype == Subtype::Redact)
            .map(|a| {
                let st = a.redact.clone().unwrap_or_default();
                let ro = self.get_dict(a.id).and_then(|d| d.get("RO").and_then(Obj::as_ref_id));
                RedactRegion {
                    id: a.id,
                    page,
                    quads: quads_user(&a, &geo),
                    rect: geo.to_page.inverse().transform_rect_bbox(a.rect),
                    interior: st.interior,
                    overlay_text: st.overlay_text.clone(),
                    repeat: st.repeat,
                    font_size: st.text.size / geo.unit,
                    text_color: st.text.color,
                    align: st.text.align,
                    overlay_form: ro,
                }
            })
            .collect()
    }

    /// The redaction marks of every page.
    pub fn all_redaction_regions(&self) -> Vec<RedactRegion> {
        (0..self.page_count()).flat_map(|p| self.redaction_regions(p)).collect()
    }
}
