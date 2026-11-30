//! Free text: text boxes, typewriter text (`/IT /FreeTextTypeWriter`) and
//! callouts (`/IT /FreeTextCallout`, `/CL` with a line ending). The text
//! is wrapped in the box and aligned (`/Q`); its font, size and colour
//! are written three ways that agree: `/DA` (resource name, size, colour),
//! `/DS` (CSS) and the rich text `/RC` (XHTML), so that every reader that
//! draws free text again shows what the appearance shows. A standard font
//! is used when WinAnsi has every character, else a system font, subset
//! and embedded (Croatian č ć đ, other scripts).

use pdfrust_core::kurbo::{Affine, Point, Rect, Vec2};

use crate::draw::{self, Pen};
use crate::model::{color_obj, page_rotation, write_border, Annotation, Border, Built, LineEnding, Shape, TextStyle};
use crate::obj::{Dict, Id, Obj};
use crate::session::{EditSession, PageGeo};
use crate::shapes::TextFont;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FreeTextKind {
    /// A text box (border and fill as given).
    Box,
    /// Typewriter text: no border or fill, the box fits the text.
    TypeWriter,
    /// A text box with a callout line to a point.
    Callout,
}

/// A new free text annotation ([`EditSession::add_free_text`]); page space.
#[derive(Debug, Clone, PartialEq)]
pub struct FreeTextSpec {
    pub page: usize,
    pub kind: FreeTextKind,
    /// The box as shown (for typewriter text its upper left corner
    /// counts; the size fits the text).
    pub rect: Rect,
    pub text: String,
    pub style: TextStyle,
    /// Border colour (`None`: no border).
    pub border_color: Option<[f32; 3]>,
    /// Background (`None`: transparent).
    pub fill: Option<[f32; 3]>,
    pub border: Border,
    pub opacity: f32,
    /// Callout: the point the line points at, and an optional knee.
    pub callout_tip: Option<Point>,
    pub callout_knee: Option<Point>,
    pub ending: LineEnding,
    /// Degrees, counter-clockwise as shown (not for callouts).
    pub rotation: f64,
}

impl FreeTextSpec {
    pub fn text_box(page: usize, rect: Rect, text: &str, style: TextStyle) -> Self {
        FreeTextSpec {
            page,
            kind: FreeTextKind::Box,
            rect,
            text: text.into(),
            style,
            border_color: Some(style.color),
            fill: None,
            border: Border::solid(1.0),
            opacity: 1.0,
            callout_tip: None,
            callout_knee: None,
            ending: LineEnding::None,
            rotation: 0.0,
        }
    }

    pub fn typewriter(page: usize, at: Point, text: &str, style: TextStyle) -> Self {
        FreeTextSpec {
            kind: FreeTextKind::TypeWriter,
            border_color: None,
            border: Border::solid(0.0),
            ..Self::text_box(page, Rect::new(at.x, at.y, at.x, at.y), text, style)
        }
    }

    pub fn callout(page: usize, rect: Rect, tip: Point, text: &str, style: TextStyle) -> Self {
        FreeTextSpec {
            kind: FreeTextKind::Callout,
            callout_tip: Some(tip),
            ending: LineEnding::OpenArrow,
            ..Self::text_box(page, rect, text, style)
        }
    }
}

/// Space between the border and the text, points.
const PAD: f64 = 2.0;

fn line_height(asc: f64, desc: f64) -> f64 {
    (asc + desc) * 1.15
}

/// `/DS` for a style.
pub(crate) fn ds_string(t: &TextStyle, size: f64) -> String {
    let mut f = String::new();
    if t.bold {
        f.push_str("bold ");
    }
    if t.italic {
        f.push_str("italic ");
    }
    format!("font: {f}{}pt {}; text-align:{}; color:{}", draw::fmt_num(size), t.css_family(), t.align.css(), draw::hex_color(t.color))
}

/// The rich text (`/RC`, XHTML) for plain text in a style.
pub fn rich_text(text: &str, t: &TextStyle, size: f64) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\"?><body xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:xfa=\"http://www.xfa.org/schema/xfa-data/1.0/\" xfa:APIVersion=\"Acrobat:11.0.0\" xfa:spec=\"2.0.2\" style=\"",
    );
    s.push_str(&format!(
        "font-size:{}pt;text-align:{};color:{};font-weight:{};font-style:{};font-family:{};font-stretch:normal\">",
        draw::fmt_num(size),
        t.align.css(),
        draw::hex_color(t.color),
        if t.bold { "bold" } else { "normal" },
        if t.italic { "italic" } else { "normal" },
        t.css_family(),
    ));
    for para in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        s.push_str("<p dir=\"ltr\">");
        s.push_str(&draw::xml_escape(para));
        s.push_str("</p>");
    }
    s.push_str("</body>");
    s
}

/// Plain text of rich text (`/RC`): paragraphs as lines, tags dropped,
/// entities decoded.
pub fn rich_text_plain(rc: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    let b = rc.as_bytes();
    let mut in_body = !rc.contains("<body");
    let mut first_p = true;
    while i < b.len() {
        if b[i] == b'<' {
            let end = rc[i..].find('>').map_or(b.len(), |e| i + e + 1);
            let tag = &rc[i..end];
            let name: String = tag.trim_start_matches(['<', '/']).chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
            if name == "body" {
                in_body = !tag.starts_with("</");
            } else if in_body && (name == "p" && !tag.starts_with("</")) {
                if !first_p {
                    out.push('\n');
                }
                first_p = false;
            } else if in_body && name == "br" {
                out.push('\n');
            }
            i = end;
        } else if b[i] == b'&' {
            let end = rc[i..].find(';').map_or(i + 1, |e| i + e + 1);
            let ent = &rc[i..end];
            let c = match ent {
                "&amp;" => Some('&'),
                "&lt;" => Some('<'),
                "&gt;" => Some('>'),
                "&quot;" => Some('"'),
                "&apos;" => Some('\''),
                e if e.starts_with("&#x") => u32::from_str_radix(e.trim_start_matches("&#x").trim_end_matches(';'), 16).ok().and_then(char::from_u32),
                e if e.starts_with("&#") => e.trim_start_matches("&#").trim_end_matches(';').parse().ok().and_then(char::from_u32),
                _ => None,
            };
            if in_body {
                match c {
                    Some(c) => out.push(c),
                    None => out.push_str(ent),
                }
            }
            i = end.max(i + 1);
        } else {
            let next = rc[i..].find(['<', '&']).map_or(b.len(), |e| i + e);
            if in_body {
                out.push_str(&rc[i..next]);
            }
            i = next;
        }
    }
    out
}

/// Write `/DA`, `/DS`, `/RC` and `/Q` from the text and style of `a`.
pub(crate) fn write_text_entries(d: &mut Dict, a: &Annotation, unit: f64) {
    let t = a.text.unwrap_or_default();
    let size = t.size / unit;
    let c = t.color;
    let mut da = format!("{} {} {} rg /{} {} Tf", draw::fmt_num(c[0] as f64), draw::fmt_num(c[1] as f64), draw::fmt_num(c[2] as f64), t.da_name(), draw::fmt_num(size));
    if let Some(bc) = a.color.filter(|bc| *bc != c) {
        da.push_str(&format!(" {} {} {} RG", draw::fmt_num(bc[0] as f64), draw::fmt_num(bc[1] as f64), draw::fmt_num(bc[2] as f64)));
    }
    d.set("DA", Obj::text(&da));
    d.set("DS", Obj::text(&ds_string(&t, size)));
    d.set("RC", Obj::text(&rich_text(&a.contents, &t, size)));
    d.set("Q", Obj::Int(t.align.q()));
}

impl EditSession {
    /// A text box, typewriter text or callout.
    pub fn add_free_text(&mut self, spec: &FreeTextSpec) -> Result<Id, String> {
        self.check_annotate()?;
        let geo = *self.page_count_check(spec.page)?;
        let unit = geo.unit;
        let text = crate::font::nfc(&spec.text);
        let mut style = spec.style;
        style.size = style.size.max(1.0);
        let mut inner = Rect::from_points(Point::new(spec.rect.x0, spec.rect.y0), Point::new(spec.rect.x1, spec.rect.y1));
        if spec.kind == FreeTextKind::TypeWriter || inner.width() < 2.0 || inner.height() < 2.0 {
            inner = fit_box(&text, &style, Point::new(inner.x0, inner.y0), spec.border.width);
        }
        let ru = geo.to_page.inverse().transform_rect_bbox(inner);
        let border_color = spec.border_color.unwrap_or(style.color);
        let mut d = self.annot_base(spec.page, "FreeText", ru, border_color);
        let mut border = spec.border.clone();
        if spec.border_color.is_none() {
            border.width = 0.0;
        }
        write_border(&mut d, &border, unit);
        d.set("C", color_obj(spec.fill));
        if spec.opacity < 1.0 {
            d.set("CA", Obj::num((spec.opacity.clamp(0.0, 1.0) as f64 * 1000.0).round() / 1000.0));
        }
        d.set("Contents", Obj::text(&text));
        let mut probe = crate::shapes::dummy_annotation();
        probe.text = Some(style);
        probe.contents = text.clone();
        probe.color = Some(border_color);
        write_text_entries(&mut d, &probe, unit);
        match spec.kind {
            FreeTextKind::TypeWriter => d.set("IT", Obj::name("FreeTextTypeWriter")),
            FreeTextKind::Callout => {
                d.set("IT", Obj::name("FreeTextCallout"));
                let tip = spec.callout_tip.ok_or("a callout needs the point it points at")?;
                let mut cl = vec![tip];
                if let Some(k) = spec.callout_knee {
                    cl.push(k);
                }
                cl.push(attach_point(inner, *cl.last().unwrap()));
                let flat: Vec<f64> = cl.iter().map(|&p| geo.to_user(p)).flat_map(|p| [p.x, p.y]).collect();
                d.set("CL", Obj::nums(&flat));
                d.set("LE", Obj::name(spec.ending.name()));
                // /RD: the box inside /Rect.
                d.set("RD", Obj::nums(&[0.0; 4]));
            }
            FreeTextKind::Box => {}
        }
        let total = (page_rotation(&geo) + if spec.kind == FreeTextKind::Callout { 0.0 } else { spec.rotation }).rem_euclid(360.0);
        if total != 0.0 {
            d.set("Rotate", Obj::num(total));
        }
        self.insert_free_text(spec.page, d, inner, spec.rotation)
    }

    /// Insert a free text whose box (page space, before turning) is known
    /// now but not readable from the dictionary yet (no appearance).
    fn insert_free_text(&mut self, page: usize, d: Dict, inner: Rect, rotation: f64) -> Result<Id, String> {
        let geo = *self.page_count_check(page)?;
        let id = self.add(Obj::Dict(d));
        let mut annots = self.page_annots(page);
        annots.push(Obj::reference(id));
        self.set_page_annots(page, annots);
        let mut a = self.annotation(page, id).ok_or("the annotation is missing")?;
        a.shape = Shape::Box { inner };
        if a.callout.is_empty() {
            a.rotation = rotation.rem_euclid(360.0);
        }
        let built = self.build_appearance(&a, &geo)?;
        let mut d = self.get_dict(id).ok_or("the annotation is missing")?;
        self.set_appearance(&mut d, built);
        self.put(id, Obj::Dict(d));
        self.touch(page);
        Ok(id)
    }
}

/// A box (page space) that fits `text` with its upper left corner at `at`.
fn fit_box(text: &str, t: &TextStyle, at: Point, border: f64) -> Rect {
    let font = TextFont::new(&[text], t.std_font());
    let (asc, desc) = font.metrics(t.size);
    let lines: Vec<&str> = text.split('\n').collect();
    let w = lines.iter().map(|l| font.width(l, t.size)).fold(0.0, f64::max);
    let h = line_height(asc, desc) * lines.len().max(1) as f64;
    let m = PAD + border.max(0.0);
    Rect::new(at.x, at.y, at.x + w + 2.0 * m + 1.0, at.y + h + 2.0 * m)
}

/// Where a callout line meets the box: the middle of the side nearest to
/// `from`.
fn attach_point(b: Rect, from: Point) -> Point {
    let c = b.center();
    let sides = [Point::new(b.x0, c.y), Point::new(b.x1, c.y), Point::new(c.x, b.y0), Point::new(c.x, b.y1)];
    sides.into_iter().min_by(|p, q| (*p - from).hypot().total_cmp(&(*q - from).hypot())).unwrap_or(c)
}

pub(crate) fn ap_free_text(s: &mut EditSession, a: &Annotation, geo: &PageGeo) -> Result<Built, String> {
    let Shape::Box { inner } = a.shape else { return Err("no box".into()) };
    let unit = geo.unit;
    let t = a.text.unwrap_or_default();
    let typewriter = a.intent.as_deref() == Some("FreeTextTypeWriter");
    // Typewriter text: the box follows the text (upper left corner kept).
    let inner = if typewriter && a.rotation == 0.0 {
        let tl = Point::new(inner.x0, inner.y0);
        fit_box(&a.contents, &t, tl, a.border.width)
    } else {
        inner
    };
    let callout = !a.callout.is_empty();
    let total = (page_rotation(geo) + if callout { (a.rotation / 90.0).round() * 90.0 } else { a.rotation }).rem_euclid(360.0);
    let (w, h) = (inner.width() / unit, inner.height() / unit);
    let c = geo.to_user(inner.center());
    let bw = a.border.width / unit;
    let size = t.size / unit;
    // The box in its own space: (0, 0) - (w, h), x along the text.
    let mut p = Pen::new();
    let mut font = TextFont::new(&[a.contents.as_str()], t.std_font());
    let rot = Affine::rotate(total.to_radians());
    let local_to_user = Affine::translate(c.to_vec2()) * rot * Affine::translate((-w * 0.5, -h * 0.5));
    let mut extra = Vec::new();
    let mut extent: Vec<Point> = Vec::new();
    if callout {
        // The line, in user space: tip, knee, the side of the box.
        let mut pts: Vec<Point> = a.callout.iter().map(|&q| geo.to_user(q)).collect();
        let box_user = local_to_user.transform_rect_bbox(Rect::new(0.0, 0.0, w, h));
        let from = if pts.len() >= 3 { pts[pts.len() - 2] } else { pts[0] };
        let end = attach_point(box_user, from);
        if pts.len() >= 2 {
            let n = pts.len();
            pts[n - 1] = end;
        } else {
            pts.push(end);
        }
        p.save();
        p.rgb(a.color.unwrap_or(t.color), true).rgb(a.color.unwrap_or(t.color), false).width(bw.max(0.5)).cap_join(0, 0);
        p.polyline(&pts, false).stroke();
        let out = pts[0] - pts[1];
        let out = if out.hypot() > 1e-9 { out / out.hypot() } else { Vec2::new(1.0, 0.0) };
        let kind = a.endings[0];
        draw::ending(&mut p, kind, pts[0], out, bw.max(0.5), kind.is_closed());
        extent.extend(draw::ending_points(kind, pts[0], out, bw.max(0.5)));
        extent.extend(pts.iter().copied());
        p.restore();
        extra.push(("CL".to_string(), Obj::nums(&pts.iter().flat_map(|q| [q.x, q.y]).collect::<Vec<_>>())));
        p.save().cm(local_to_user);
    }
    // Background and border.
    if let Some(fill) = a.interior {
        p.rgb(fill, false).rect(Rect::new(0.0, 0.0, w, h)).fill();
    }
    if bw > 0.0 {
        if let Some(bc) = a.color {
            p.rgb(bc, true).width(bw);
            let dash = a.border.pattern(1.0 / unit);
            if !dash.is_empty() {
                p.dash(&dash);
            }
            match a.border.cloudy {
                Some(i) => {
                    let poly = [Point::new(0.0, 0.0), Point::new(w, 0.0), Point::new(w, h), Point::new(0.0, h)];
                    draw::cloud_polygon(&mut p, &poly, i, bw);
                    p.stroke();
                }
                None => {
                    p.rect(Rect::new(bw * 0.5, bw * 0.5, w - bw * 0.5, h - bw * 0.5)).stroke();
                }
            }
            if !dash.is_empty() {
                p.dash(&[]);
            }
        }
    }
    // The text, wrapped, clipped to the box.
    let m = PAD / unit + bw;
    let avail = (w - 2.0 * m).max(1.0);
    let lines = draw::wrap(&a.contents, if typewriter { 0.0 } else { avail }, &|l| font.width(l, size));
    let (asc, desc) = font.metrics(size);
    let lh = line_height(asc, desc);
    p.save().rect(Rect::new(m * 0.5, m * 0.5, w - m * 0.5, h - m * 0.5)).raw("W n\n");
    let mut y = h - m - asc;
    for line in &lines {
        let lw = font.width(line, size);
        let x = match t.align {
            crate::model::Align::Left => m,
            crate::model::Align::Center => (w - lw) * 0.5,
            crate::model::Align::Right => w - m - lw,
        };
        if !line.is_empty() {
            font.show(&mut p, line, Affine::translate((x, y)), size, t.color);
        }
        y -= lh;
    }
    p.restore();
    let resources = font.resources(s);
    let mut b = if callout {
        p.restore();
        let box_user = local_to_user.transform_rect_bbox(Rect::new(0.0, 0.0, w, h));
        extent.extend([Point::new(box_user.x0, box_user.y0), Point::new(box_user.x1, box_user.y1)]);
        let rect = crate::model::bbox_of(extent).unwrap_or(box_user).inflate(bw + 1.0, bw + 1.0);
        let mut b = Built::new(p.s, rect, rect, a.opacity);
        b.rd = Some([box_user.x0 - rect.x0, box_user.y0 - rect.y0, rect.x1 - box_user.x1, rect.y1 - box_user.y1]);
        b
    } else {
        let tb = rot.transform_rect_bbox(Rect::new(0.0, 0.0, w, h));
        let rect = Rect::new(c.x - tb.width() * 0.5, c.y - tb.height() * 0.5, c.x + tb.width() * 0.5, c.y + tb.height() * 0.5);
        let mut b = Built::new(p.s, Rect::new(0.0, 0.0, w, h), rect, a.opacity);
        if total != 0.0 {
            b.matrix = Some(rot);
        }
        b
    };
    b.resources = resources;
    b.extra.extend(extra);
    b.extra.push(("Rotate".into(), Obj::num(total.round())));
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_text_round_trips_plain_text() {
        let t = TextStyle::default();
        let rc = rich_text("Čađ & <b>\nšž", &t, 12.0);
        assert!(rc.contains("&amp; &lt;b&gt;"));
        assert_eq!(rich_text_plain(&rc), "Čađ & <b>\nšž");
        assert_eq!(rich_text_plain("<body><p>a<span>b</span></p><p>c&#269;</p></body>"), "ab\ncč");
    }
}
