//! XFDF (ISO 19444-1): form data and annotations in XML, read and written
//! with the small XML module of this crate (`xml.rs`).

use crate::exchange::{name_tree, ExportOptions, FieldData, ImportReport, NameTree, XAnnot, XPopup};
use crate::session::EditSession;
use crate::xml::{self, Element, Node};

pub const XFDF_NS: &str = "http://ns.adobe.com/xfdf/";
const MAX_ANNOTS: usize = 200_000;

/// The contents of an XFDF file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct XfdfData {
    pub fields: Vec<FieldData>,
    pub annotations: Vec<XAnnot>,
    /// `<f href>`.
    pub file: Option<String>,
}

const TYPES: [(&str, &str); 14] = [
    ("Text", "text"),
    ("FreeText", "freetext"),
    ("Line", "line"),
    ("Square", "square"),
    ("Circle", "circle"),
    ("Polygon", "polygon"),
    ("PolyLine", "polyline"),
    ("Highlight", "highlight"),
    ("Underline", "underline"),
    ("Squiggly", "squiggly"),
    ("StrikeOut", "strikeout"),
    ("Ink", "ink"),
    ("Stamp", "stamp"),
    ("Caret", "caret"),
];

const FLAGS: [(u32, &str); 10] = [
    (1, "invisible"),
    (2, "hidden"),
    (4, "print"),
    (8, "nozoom"),
    (16, "norotate"),
    (32, "noview"),
    (64, "readonly"),
    (128, "locked"),
    (256, "togglenoview"),
    (512, "lockedcontents"),
];

fn n(v: f64) -> String {
    let mut b = Vec::new();
    crate::obj::write_real(&mut b, v);
    String::from_utf8(b).unwrap_or_default()
}

fn nums(v: &[f64]) -> String {
    v.iter().map(|x| n(*x)).collect::<Vec<_>>().join(",")
}

fn points(v: &[f64]) -> String {
    v.chunks_exact(2).map(|p| format!("{},{}", n(p[0]), n(p[1]))).collect::<Vec<_>>().join(";")
}

/// `#RRGGBB` for a colour of 1, 3 or 4 components.
fn hex_color(c: &[f64]) -> Option<String> {
    let rgb = match c.len() {
        1 => [c[0]; 3],
        3 => [c[0], c[1], c[2]],
        4 => {
            let k = c[3];
            [(1.0 - c[0]) * (1.0 - k), (1.0 - c[1]) * (1.0 - k), (1.0 - c[2]) * (1.0 - k)]
        }
        _ => return None,
    };
    Some(format!("#{:02X}{:02X}{:02X}", to8(rgb[0]), to8(rgb[1]), to8(rgb[2])))
}

fn to8(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn parse_color(s: &str) -> Option<Vec<f64>> {
    let h = s.trim().strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(|v| ((v as f64 / 255.0) * 1000.0).round() / 1000.0);
    Some(vec![c(0)?, c(2)?, c(4)?])
}

fn parse_nums(s: &str) -> Vec<f64> {
    s.split([',', ';', ' ', '\n', '\t', '\r']).filter(|t| !t.is_empty()).filter_map(|t| t.parse().ok()).filter(|v: &f64| v.is_finite()).collect()
}

fn field_element(t: &NameTree<'_>, out: &mut Element) {
    let mut e = Element::new("field").with_attr("name", &t.partial);
    if let Some(v) = t.value {
        for val in &v.values {
            let mut ve = Element::new("value");
            ve.push_text(val);
            e.push(ve);
        }
        if v.values.is_empty() {
            e.push(Element::new("value"));
        }
    }
    for k in &t.kids {
        field_element(k, &mut e);
    }
    out.push(e);
}

fn annot_element(a: &XAnnot) -> Element {
    let tag = TYPES.iter().find(|(s, _)| *s == a.subtype).map_or("text", |(_, t)| *t);
    let mut e = Element::new(tag)
        .with_attr("page", &a.page.to_string())
        .with_attr("rect", &nums(&a.rect))
        .with_attr("name", &a.name);
    let flags: Vec<&str> = FLAGS.iter().filter(|(b, _)| a.flags & b != 0).map(|(_, s)| *s).collect();
    if !flags.is_empty() {
        e.set_attr("flags", &flags.join(","));
    }
    if let Some(c) = a.color.as_deref().and_then(hex_color) {
        e.set_attr("color", &c);
    }
    if let Some(c) = a.interior.as_deref().and_then(hex_color) {
        e.set_attr("interior-color", &c);
    }
    let opt = |e: &mut Element, k: &str, v: &Option<String>| {
        if let Some(v) = v {
            e.set_attr(k, v);
        }
    };
    opt(&mut e, "title", &a.author);
    opt(&mut e, "subject", &a.subject);
    opt(&mut e, "date", &a.modified);
    opt(&mut e, "creationdate", &a.created);
    opt(&mut e, "inreplyto", &a.in_reply_to);
    opt(&mut e, "state", &a.state);
    opt(&mut e, "statemodel", &a.state_model);
    if let Some(rt) = &a.reply_type {
        e.set_attr("replyType", if rt == "Group" { "group" } else { "reply" });
    }
    if let Some(o) = a.opacity {
        e.set_attr("opacity", &n(o));
    }
    if let Some(w) = a.border_width {
        e.set_attr("width", &n(w));
    }
    if let Some(d) = &a.dash {
        e.set_attr("style", "dash");
        e.set_attr("dashes", &nums(d));
    }
    if let Some(i) = &a.icon {
        e.set_attr("icon", i);
    }
    if a.open {
        e.set_attr("open", "yes");
    }
    if !a.quads.is_empty() {
        e.set_attr("coords", &nums(&a.quads));
    }
    if let Some(l) = a.line {
        e.set_attr("start", &format!("{},{}", n(l[0]), n(l[1])));
        e.set_attr("end", &format!("{},{}", n(l[2]), n(l[3])));
    }
    if let Some((h, t)) = &a.line_endings {
        e.set_attr("head", h);
        e.set_attr("tail", t);
    }
    if a.subtype == "FreeText" {
        e.set_attr("justification", ["left", "centered", "right"][a.align.min(2) as usize]);
    }
    if let Some(c) = &a.contents {
        let mut ce = Element::new("contents");
        ce.push_text(c);
        e.push(ce);
    }
    if let Some(rc) = &a.rich_contents {
        let mut ce = Element::new("contents-richtext");
        match xml::parse(rc) {
            Ok(doc) => ce.push(doc.root),
            Err(_) => ce.push_text(rc),
        }
        e.push(ce);
    }
    if let Some(da) = &a.da {
        let mut de = Element::new("defaultappearance");
        de.push_text(da);
        e.push(de);
    }
    if !a.ink.is_empty() {
        let mut il = Element::new("inklist");
        for s in &a.ink {
            let mut g = Element::new("gesture");
            g.push_text(&points(s));
            il.push(g);
        }
        e.push(il);
    }
    if !a.vertices.is_empty() {
        let mut v = Element::new("vertices");
        v.push_text(&points(&a.vertices));
        e.push(v);
    }
    if let Some(p) = &a.popup {
        let mut pe = Element::new("popup").with_attr("rect", &nums(&p.rect)).with_attr("page", &a.page.to_string());
        if p.open {
            pe.set_attr("open", "yes");
        }
        e.push(pe);
    }
    e
}

/// The XFDF document of `data` (UTF-8).
pub fn write(data: &XfdfData) -> String {
    let mut root = Element::new("xfdf").with_attr("xmlns", XFDF_NS).with_attr("xml:space", "preserve");
    if let Some(f) = &data.file {
        root.push(Element::new("f").with_attr("href", f));
    }
    if !data.fields.is_empty() {
        let mut fields = Element::new("fields");
        for t in name_tree(&data.fields) {
            field_element(&t, &mut fields);
        }
        root.push(fields);
    }
    if !data.annotations.is_empty() {
        let mut annots = Element::new("annots");
        for a in &data.annotations {
            annots.push(annot_element(a));
        }
        root.push(annots);
    }
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml::write_pretty(&root, 0, &mut out);
    out
}

fn read_fields(e: &Element, prefix: &str, depth: usize, out: &mut Vec<FieldData>) {
    if depth > 64 {
        return;
    }
    for f in e.elements().filter(|c| c.local() == "field") {
        let partial = f.attr("name").unwrap_or("");
        let name = if prefix.is_empty() { partial.to_owned() } else { format!("{prefix}.{partial}") };
        let values: Vec<String> = f.elements().filter(|c| c.local() == "value" || c.local() == "value-richtext").map(|v| v.text()).collect();
        if f.elements().any(|c| c.local() == "value" || c.local() == "value-richtext") {
            let values = if values.len() == 1 && values[0].is_empty() { Vec::new() } else { values };
            out.push(FieldData { name: name.clone(), values, state: false });
        }
        read_fields(f, &name, depth + 1, out);
    }
}

fn read_annot(e: &Element) -> Option<XAnnot> {
    let subtype = TYPES.iter().find(|(_, t)| t.eq_ignore_ascii_case(e.local()))?.0.to_owned();
    let rect = parse_nums(e.attr("rect")?);
    if rect.len() != 4 {
        return None;
    }
    let page = e.attr("page").and_then(|p| p.trim().parse::<usize>().ok()).unwrap_or(usize::MAX);
    let s = |k: &str| e.attr(k).map(str::to_owned);
    let mut flags = 0;
    for f in e.attr("flags").unwrap_or("").split(',') {
        if let Some((b, _)) = FLAGS.iter().find(|(_, n)| n.eq_ignore_ascii_case(f.trim())) {
            flags |= b;
        }
    }
    let pt = |k: &str| {
        let v = parse_nums(e.attr(k)?);
        (v.len() == 2).then(|| (v[0], v[1]))
    };
    let line = match (pt("start"), pt("end")) {
        (Some(a), Some(b)) => Some([a.0, a.1, b.0, b.1]),
        _ => None,
    };
    let child_text = |n: &str| e.child(n).map(|c| c.text());
    let rich = e.child("contents-richtext").map(|c| {
        let mut out = String::new();
        for n in &c.children {
            match n {
                Node::Element(x) => xml::write_element(x, &mut out),
                Node::Text(t) | Node::CData(t) => out.push_str(t),
                _ => {}
            }
        }
        out.trim().to_owned()
    });
    let popup = e.child("popup").and_then(|p| {
        let r = parse_nums(p.attr("rect")?);
        (r.len() == 4).then(|| XPopup {
            rect: [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])],
            open: p.attr("open").is_some_and(|o| o == "yes" || o == "true"),
        })
    });
    let ink = e
        .child("inklist")
        .map(|il| il.elements().filter(|g| g.local() == "gesture").map(|g| parse_nums(&g.text())).filter(|v| v.len() >= 2).collect())
        .unwrap_or_default();
    Some(XAnnot {
        subtype,
        page,
        rect: [rect[0].min(rect[2]), rect[1].min(rect[3]), rect[0].max(rect[2]), rect[1].max(rect[3])],
        name: s("name").unwrap_or_default(),
        author: s("title"),
        contents: child_text("contents"),
        rich_contents: rich.filter(|r| !r.is_empty()),
        subject: s("subject"),
        modified: s("date"),
        created: s("creationdate"),
        color: e.attr("color").and_then(parse_color),
        interior: e.attr("interior-color").and_then(parse_color),
        opacity: e.attr("opacity").and_then(|o| o.trim().parse().ok()),
        flags,
        border_width: e.attr("width").and_then(|w| w.trim().parse().ok()),
        dash: e.attr("dashes").map(parse_nums).filter(|d| !d.is_empty()),
        icon: s("icon"),
        open: e.attr("open").is_some_and(|o| o == "yes" || o == "true"),
        quads: e.attr("coords").map(parse_nums).unwrap_or_default(),
        ink,
        vertices: e.child("vertices").map(|v| parse_nums(&v.text())).unwrap_or_default(),
        line,
        line_endings: match (e.attr("head"), e.attr("tail")) {
            (None, None) => None,
            (h, t) => Some((h.unwrap_or("None").to_owned(), t.unwrap_or("None").to_owned())),
        },
        da: child_text("defaultappearance"),
        align: match e.attr("justification") {
            Some("centered") => 1,
            Some("right") => 2,
            _ => 0,
        },
        in_reply_to: s("inreplyto"),
        reply_type: e.attr("replyType").map(|r| if r.eq_ignore_ascii_case("group") { "Group".into() } else { "R".into() }),
        state: s("state"),
        state_model: s("statemodel"),
        popup,
    })
}

/// Read an XFDF document (UTF-8 or UTF-16 bytes).
pub fn parse(bytes: &[u8]) -> Result<XfdfData, String> {
    let text = xml::decode_bytes(bytes).map_err(|e| e.to_string())?;
    let doc = xml::parse(&text).map_err(|e| e.to_string())?;
    if doc.root.local() != "xfdf" {
        return Err("this is not an XFDF document".into());
    }
    let mut out = XfdfData { file: doc.root.child("f").and_then(|f| f.attr("href")).map(str::to_owned), ..Default::default() };
    if let Some(fields) = doc.root.child("fields") {
        read_fields(fields, "", 0, &mut out.fields);
    }
    if let Some(annots) = doc.root.child("annots") {
        for a in annots.elements().take(MAX_ANNOTS) {
            if let Some(x) = read_annot(a) {
                out.annotations.push(x);
            }
        }
    }
    Ok(out)
}

impl EditSession {
    /// The form data and annotations as an XFDF document.
    pub fn export_xfdf(&mut self, opts: &ExportOptions) -> String {
        let data = XfdfData {
            fields: if opts.fields { self.export_field_data(opts) } else { Vec::new() },
            annotations: if opts.annotations { self.export_annotations(opts) } else { Vec::new() },
            file: opts.file_name.clone(),
        };
        write(&data)
    }

    /// Import an XFDF document: its field values and annotations.
    pub fn import_xfdf(&mut self, bytes: &[u8]) -> Result<ImportReport, String> {
        let data = parse(bytes)?;
        Ok(self.import_data(&data.fields, &data.annotations))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let a = XAnnot {
            subtype: "Ink".into(),
            page: 1,
            rect: [10.0, 20.0, 110.0, 70.5],
            name: "n1".into(),
            author: Some("Ivana Kovačić".into()),
            contents: Some("Bilješka: čćđšž <&>".into()),
            color: Some(vec![1.0, 0.0, 0.0]),
            flags: 4 | 16,
            border_width: Some(2.0),
            ink: vec![vec![10.0, 20.0, 50.0, 60.0], vec![1.0, 2.0, 3.0, 4.0]],
            popup: Some(XPopup { rect: [200.0, 200.0, 400.0, 300.0], open: true }),
            in_reply_to: Some("n0".into()),
            reply_type: Some("R".into()),
            ..Default::default()
        };
        let data = XfdfData {
            fields: vec![
                FieldData { name: "a.b".into(), values: vec!["Žuta kuća".into()], state: false },
                FieldData { name: "list".into(), values: vec!["x".into(), "y".into()], state: false },
            ],
            annotations: vec![a.clone()],
            file: Some("dokument.pdf".into()),
        };
        let s = write(&data);
        let back = parse(s.as_bytes()).unwrap();
        assert_eq!(back.fields, data.fields);
        assert_eq!(back.file, data.file);
        assert_eq!(back.annotations[0], a);
    }
}
