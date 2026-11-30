//! Appearance streams for annotations created from exchanged data (FDF,
//! XFDF): text markup, notes, shapes, lines, ink, polygons, free text,
//! stamps and carets, each drawn from the annotation's own entries so that
//! every reader shows it the same way.

use pdfrust_core::kurbo::Rect;

use crate::annot::form_xobject;
use crate::exchange::XAnnot;
use crate::font::{Encoder, StdFont};
use crate::form::{num, parse_da, wrap};
use crate::obj::{Dict, Obj};

fn color(out: &mut String, c: &[f64], stroke: bool) -> bool {
    let op = match (c.len(), stroke) {
        (1, false) => "g",
        (1, true) => "G",
        (3, false) => "rg",
        (3, true) => "RG",
        (4, false) => "k",
        (4, true) => "K",
        _ => return false,
    };
    for v in c {
        num(out, v.clamp(0.0, 1.0));
        out.push(' ');
    }
    out.push_str(op);
    out.push('\n');
    true
}

fn pt(out: &mut String, x: f64, y: f64) {
    num(out, x);
    out.push(' ');
    num(out, y);
    out.push(' ');
}

fn gs(opacity: f64, multiply: bool) -> Dict {
    let mut g = Dict::new().with("Type", Obj::name("ExtGState")).with("CA", Obj::num(opacity)).with("ca", Obj::num(opacity));
    if multiply {
        g.set("BM", Obj::name("Multiply"));
    }
    Dict::new().with("ExtGState", Obj::Dict(Dict::new().with("GS0", Obj::Dict(g))))
}

fn path(out: &mut String, pts: &[f64], close: bool) {
    for (i, p) in pts.chunks_exact(2).enumerate() {
        pt(out, p[0], p[1]);
        out.push_str(if i == 0 { "m\n" } else { "l\n" });
    }
    if close {
        out.push_str("h\n");
    }
}

/// An ellipse path inside `r` (for other modules).
pub(crate) fn ellipse_path(out: &mut String, r: Rect) {
    ellipse(out, r);
}

/// An ellipse inside `r` (four Bézier curves).
fn ellipse(out: &mut String, r: Rect) {
    let (cx, cy, rx, ry) = ((r.x0 + r.x1) * 0.5, (r.y0 + r.y1) * 0.5, r.width() * 0.5, r.height() * 0.5);
    let k = 0.552_284_75;
    pt(out, cx + rx, cy);
    out.push_str("m\n");
    let seg = |out: &mut String, a: [f64; 6]| {
        for v in a {
            num(out, v);
            out.push(' ');
        }
        out.push_str("c\n");
    };
    seg(out, [cx + rx, cy + ry * k, cx + rx * k, cy + ry, cx, cy + ry]);
    seg(out, [cx - rx * k, cy + ry, cx - rx, cy + ry * k, cx - rx, cy]);
    seg(out, [cx - rx, cy - ry * k, cx - rx * k, cy - ry, cx, cy - ry]);
    seg(out, [cx + rx * k, cy - ry, cx + rx, cy - ry * k, cx + rx, cy]);
}

/// A line ending (`/LE`) at `(x, y)`, the line coming from `(fx, fy)`.
fn ending(out: &mut String, style: &str, x: f64, y: f64, fx: f64, fy: f64, w: f64, fill: bool) {
    let (dx, dy) = (x - fx, y - fy);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-9 {
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
    let s = (w * 4.0).max(5.0);
    match style {
        "OpenArrow" | "ClosedArrow" => {
            let (ax, ay) = (x - ux * s - uy * s * 0.5, y - uy * s + ux * s * 0.5);
            let (bx, by) = (x - ux * s + uy * s * 0.5, y - uy * s - ux * s * 0.5);
            pt(out, ax, ay);
            out.push_str("m ");
            pt(out, x, y);
            out.push_str("l ");
            pt(out, bx, by);
            out.push_str("l ");
            out.push_str(if style == "ClosedArrow" { if fill { "h B\n" } else { "h S\n" } } else { "S\n" });
        }
        "Square" => {
            pt(out, x - s * 0.5, y - s * 0.5);
            num(out, s);
            out.push(' ');
            num(out, s);
            out.push_str(if fill { " re B\n" } else { " re S\n" });
        }
        "Circle" => {
            ellipse(out, Rect::new(x - s * 0.5, y - s * 0.5, x + s * 0.5, y + s * 0.5));
            out.push_str(if fill { "B\n" } else { "S\n" });
        }
        "Butt" => {
            pt(out, x - uy * s * 0.5, y + ux * s * 0.5);
            out.push_str("m ");
            pt(out, x + uy * s * 0.5, y - ux * s * 0.5);
            out.push_str("l S\n");
        }
        _ => {}
    }
}

/// The normal appearance of `a` (its `/Rect` in user space), or `None` for
/// a type that is not drawn here.
pub(crate) fn appearance(a: &XAnnot) -> Option<Appearance> {
    let r = Rect::new(a.rect[0], a.rect[1], a.rect[2], a.rect[3]);
    let col = a.color.clone().unwrap_or_else(|| vec![1.0, 0.86, 0.2]);
    let opacity = a.opacity.unwrap_or(1.0).clamp(0.0, 1.0);
    let w = a.border_width.unwrap_or(1.0).max(0.0);
    let mut c = String::from("/GS0 gs\n");
    let res = gs(opacity, a.subtype == "Highlight");
    let mut bbox = r;
    match a.subtype.as_str() {
        "Highlight" => {
            color(&mut c, &col, false);
            for q in a.quads.chunks_exact(8) {
                // ul ur ll lr -> ll lr ur ul.
                path(&mut c, &[q[4], q[5], q[6], q[7], q[2], q[3], q[0], q[1]], true);
            }
            c.push_str("f\n");
        }
        "Underline" | "StrikeOut" | "Squiggly" => {
            color(&mut c, &col, true);
            for q in a.quads.chunks_exact(8) {
                let (ulx, uly, urx, ury, llx, lly, lrx, lry) = (q[0], q[1], q[2], q[3], q[4], q[5], q[6], q[7]);
                let h = ((ulx - llx).powi(2) + (uly - lly).powi(2)).sqrt();
                let lw = (h / 14.0).max(0.6);
                num(&mut c, lw);
                c.push_str(" w\n");
                let f = match a.subtype.as_str() {
                    "StrikeOut" => 0.5,
                    _ => 0.06 + lw / h.max(1e-6) * 0.5,
                };
                let (ax, ay) = (llx + (ulx - llx) * f, lly + (uly - lly) * f);
                let (bx, by) = (lrx + (urx - lrx) * f, lry + (ury - lry) * f);
                if a.subtype == "Squiggly" {
                    let (dx, dy) = (bx - ax, by - ay);
                    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
                    let step = (h / 6.0).max(1.5);
                    let n = (len / step).ceil().max(1.0) as usize;
                    let (nx, ny) = (-dy / len * step * 0.5, dx / len * step * 0.5);
                    for i in 0..=n {
                        let t = i as f64 / n as f64;
                        let s = if i % 2 == 0 { 0.0 } else { 1.0 };
                        pt(&mut c, ax + dx * t + nx * s, ay + dy * t + ny * s);
                        c.push_str(if i == 0 { "m\n" } else { "l\n" });
                    }
                    c.push_str("S\n");
                } else {
                    pt(&mut c, ax, ay);
                    c.push_str("m ");
                    pt(&mut c, bx, by);
                    c.push_str("l S\n");
                }
            }
        }
        "Square" | "Circle" => {
            let inner = r.inset(-w * 0.5);
            let fill = a.interior.as_ref().is_some_and(|ic| color(&mut c, ic, false));
            let stroke = w > 0.0 && color(&mut c, &col, true);
            num(&mut c, w);
            c.push_str(" w\n");
            if let Some(d) = &a.dash {
                c.push('[');
                for v in d {
                    num(&mut c, *v);
                    c.push(' ');
                }
                c.push_str("] 0 d\n");
            }
            if a.subtype == "Square" {
                pt(&mut c, inner.x0, inner.y0);
                num(&mut c, inner.width());
                c.push(' ');
                num(&mut c, inner.height());
                c.push_str(" re\n");
            } else {
                ellipse(&mut c, inner);
            }
            c.push_str(match (fill, stroke) {
                (true, true) => "B\n",
                (true, false) => "f\n",
                _ => "S\n",
            });
        }
        "Line" => {
            let l = a.line?;
            color(&mut c, &col, true);
            let fill = a.interior.as_ref().is_some_and(|ic| color(&mut c, ic, false));
            num(&mut c, w);
            c.push_str(" w 1 J\n");
            pt(&mut c, l[0], l[1]);
            c.push_str("m ");
            pt(&mut c, l[2], l[3]);
            c.push_str("l S\n");
            if let Some((s, e)) = &a.line_endings {
                ending(&mut c, s, l[0], l[1], l[2], l[3], w, fill);
                ending(&mut c, e, l[2], l[3], l[0], l[1], w, fill);
            }
        }
        "Polygon" | "PolyLine" => {
            if a.vertices.len() < 4 {
                return None;
            }
            let fill = a.subtype == "Polygon" && a.interior.as_ref().is_some_and(|ic| color(&mut c, ic, false));
            color(&mut c, &col, true);
            num(&mut c, w);
            c.push_str(" w 1 j\n");
            path(&mut c, &a.vertices, a.subtype == "Polygon");
            c.push_str(if fill { "B\n" } else { "S\n" });
        }
        "Ink" => {
            color(&mut c, &col, true);
            num(&mut c, w);
            c.push_str(" w 1 J 1 j\n");
            for s in &a.ink {
                if s.len() == 2 {
                    path(&mut c, &[s[0], s[1], s[0], s[1]], false);
                } else {
                    path(&mut c, s, false);
                }
                c.push_str("S\n");
            }
        }
        "Text" => {
            // A speech bubble (the note icon) in a 20 x 20 box, drawn
            // upright (notes do not turn with the page).
            bbox = Rect::new(0.0, 0.0, 20.0, 20.0);
            color(&mut c, &col, false);
            c.push_str("0.25 0.25 0.25 RG 0.8 w 1 j\n");
            c.push_str("1.5 18.5 m 18.5 18.5 l 18.5 6 l 9 6 l 4.5 1.5 l 4.5 6 l 1.5 6 l h B\n");
            c.push_str("0.2 0.2 0.2 RG 1.1 w 1 J\n4.5 14.5 m 15.5 14.5 l S\n4.5 11.5 m 15.5 11.5 l S\n4.5 8.8 m 11.5 8.8 l S\n");
        }
        "Caret" => {
            color(&mut c, &col, false);
            let (x0, y0, x1, y1) = (r.x0, r.y0, r.x1, r.y1);
            let mx = (x0 + x1) * 0.5;
            pt(&mut c, x0, y0);
            c.push_str("m ");
            let k = [mx, y1, mx, y1, x1, y0];
            for v in k {
                num(&mut c, v);
                c.push(' ');
            }
            c.push_str("c ");
            let k2 = [mx, y0 + (y1 - y0) * 0.35, mx, y0 + (y1 - y0) * 0.35, x0, y0];
            for v in k2 {
                num(&mut c, v);
                c.push(' ');
            }
            c.push_str("c f\n");
        }
        "Stamp" => {
            let label = a.icon.clone().unwrap_or_else(|| "Draft".into());
            let label = label.trim_start_matches("SB").trim_start_matches('#').to_owned();
            let text = split_camel(&label).to_uppercase();
            let red = [0.75, 0.1, 0.1];
            let col = a.color.clone().unwrap_or_else(|| red.to_vec());
            color(&mut c, &col, true);
            let bw = (r.height() * 0.06).max(1.0);
            num(&mut c, bw);
            c.push_str(" w\n");
            let inner = r.inset(-bw);
            pt(&mut c, inner.x0, inner.y0);
            num(&mut c, inner.width());
            c.push(' ');
            num(&mut c, inner.height());
            c.push_str(" re S\n");
            let std = StdFont { family: crate::font::Family::Helvetica, bold: true, italic: false };
            let mut enc = Encoder::for_texts(&[&text], std, None);
            let wid = enc.measure(&text) / 1000.0;
            let size = (inner.height() * 0.6).min(if wid > 0.0 { inner.width() * 0.9 / wid } else { 12.0 }).max(1.0);
            let (asc, desc) = enc.metrics();
            let shown = enc.encode(&text);
            c.push_str("BT /F0 ");
            num(&mut c, size);
            c.push_str(" Tf ");
            color(&mut c, &col, false);
            let x = inner.x0 + (inner.width() - shown.width * size / 1000.0) * 0.5;
            let y = inner.y0 + (inner.height() - size * (asc + desc) / 1000.0) * 0.5 + size * desc / 1000.0;
            pt(&mut c, x, y);
            c.push_str("Td\n");
            enc.show(&mut c, &shown);
            c.push_str("ET\n");
            return Some(text_xobject(bbox, res, c, enc));
        }
        "FreeText" => {
            let da = parse_da(a.da.as_deref().unwrap_or("/Helv 12 Tf 0 g"));
            let size = if da.size > 0.0 { da.size } else { 12.0 };
            let name = String::from_utf8_lossy(&da.font).into_owned();
            let std = StdFont::of(&name).unwrap_or_default();
            let text = a.contents.clone().unwrap_or_default();
            let mut enc = Encoder::for_texts(&[&text], std, None);
            if let Some(ic) = &a.interior {
                if color(&mut c, ic, false) {
                    pt(&mut c, r.x0, r.y0);
                    num(&mut c, r.width());
                    c.push(' ');
                    num(&mut c, r.height());
                    c.push_str(" re f\n");
                }
            }
            let bw = a.border_width.unwrap_or(1.0);
            if bw > 0.0 {
                if a.color.is_some() {
                    color(&mut c, &col, true);
                } else {
                    c.push_str("0 G\n");
                }
                num(&mut c, bw);
                c.push_str(" w\n");
                let inner = r.inset(-bw * 0.5);
                pt(&mut c, inner.x0, inner.y0);
                num(&mut c, inner.width());
                c.push(' ');
                num(&mut c, inner.height());
                c.push_str(" re S\n");
            }
            let pad = bw + 2.0;
            let avail = (r.width() - 2.0 * pad).max(1.0);
            let (asc, _) = enc.metrics();
            let mut lines = Vec::new();
            for para in text.split('\n') {
                lines.extend(wrap(&enc, para.trim_end_matches('\r'), size, avail));
            }
            // Clip to the box.
            pt(&mut c, r.x0, r.y0);
            num(&mut c, r.width());
            c.push(' ');
            num(&mut c, r.height());
            c.push_str(" re W n\nBT /F0 ");
            num(&mut c, size);
            c.push_str(" Tf ");
            c.push_str(&da.color);
            c.push('\n');
            let mut y = r.y1 - pad - size * asc / 1000.0;
            let mut last = (0.0, 0.0);
            for l in lines {
                let l = crate::font::visual_order(&l);
                let s = enc.encode(&l);
                let x = r.x0 + pad + crate::form::align(a.align, avail, s.width * size / 1000.0);
                pt(&mut c, x - last.0, y - last.1);
                c.push_str("Td\n");
                enc.show(&mut c, &s);
                last = (x, y);
                y -= size * 1.2;
            }
            c.push_str("ET\n");
            return Some(text_xobject(bbox, res, c, enc));
        }
        _ => return None,
    }
    // Drawn in user space (the box is the rectangle itself), or in the
    // note icon's own box.
    Some(Appearance { bbox, res, content: c, font: None })
}

/// An appearance with text: its font (`/F0`) is written by the caller
/// with [`Appearance::finish`].
fn text_xobject(bbox: Rect, res: Dict, c: String, enc: Encoder) -> Appearance {
    Appearance { bbox, res, content: c, font: Some(enc) }
}

/// An appearance stream before its objects are made.
pub(crate) struct Appearance {
    bbox: Rect,
    res: Dict,
    content: String,
    font: Option<Encoder>,
}

impl Appearance {
    /// The form XObject; `add` makes the indirect objects its font needs.
    pub(crate) fn finish(self, add: &mut dyn FnMut(Obj) -> crate::obj::Id) -> Obj {
        let mut res = self.res;
        if let Some(enc) = &self.font {
            let f = enc.resource(add);
            res.set("Font", Obj::Dict(Dict::new().with("F0", f)));
        }
        form_xobject(self.bbox, None, res, self.content)
    }
}

/// `NotApproved` -> `Not Approved`.
fn split_camel(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}
