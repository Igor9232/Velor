//! Push button actions (`/A`, its `/Next` chain, and `/AA /U`). Actions
//! that only change the form are executed here: ResetForm (with the
//! `/Fields` include/exclude flag) and Hide. Everything that leaves the
//! document is surfaced to the app as typed data and never performed here:
//! SubmitForm (a request; the app must ask the user before sending, and
//! [`EditSession::submit_payload`] builds the FDF, XFDF, HTML-form or PDF
//! bytes on request), ImportData (a file the app may offer to open), GoTo,
//! GoToR, URI, Launch, Named actions. No network access in this crate.
//! Push buttons without an appearance get one (background, border,
//! caption from `/MK`).

use pdfrust_core::kurbo::Rect;

use crate::exchange::{name_matches, ExportOptions, FieldData};
use crate::font::Encoder;
use crate::form::{color_ops, num, obj_str, parse_da, FieldKind, Widget};
use crate::obj::{Dict, Id, Obj};
use crate::session::EditSession;

/// Submit-form flags (PDF 32000 table 237).
pub mod submit_flags {
    pub const EXCLUDE: u32 = 1;
    pub const INCLUDE_NO_VALUE_FIELDS: u32 = 1 << 1;
    pub const EXPORT_HTML: u32 = 1 << 2;
    pub const GET_METHOD: u32 = 1 << 3;
    pub const SUBMIT_COORDINATES: u32 = 1 << 4;
    pub const XFDF: u32 = 1 << 5;
    pub const INCLUDE_APPEND_SAVES: u32 = 1 << 6;
    pub const INCLUDE_ANNOTATIONS: u32 = 1 << 7;
    pub const SUBMIT_PDF: u32 = 1 << 8;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitFormat {
    Fdf,
    Xfdf,
    /// `application/x-www-form-urlencoded`.
    Html,
    /// The whole document.
    Pdf,
}

/// A SubmitForm action: what the app shows the user before anything is
/// sent.
#[derive(Debug, Clone, PartialEq)]
pub struct SubmitRequest {
    pub url: String,
    pub flags: u32,
    pub format: SubmitFormat,
    /// The fields named by the action (fully qualified); empty: all.
    pub fields: Vec<String>,
    /// `fields` are the ones not to submit.
    pub exclude: bool,
    pub include_empty: bool,
    pub include_annotations: bool,
    pub get_method: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FormAction {
    ResetForm { fields: Vec<String>, exclude: bool },
    /// Import field values from an FDF file (the app may offer it; it is
    /// never opened here).
    ImportData { file: String },
    SubmitForm(SubmitRequest),
    /// `NextPage`, `PrevPage`, `FirstPage`, `LastPage`, `Print`, ...
    Named(String),
    /// A destination in this document: the page when it is given directly,
    /// else the named destination.
    GoTo { page: Option<usize>, named: Option<String> },
    GoToRemote { file: String, dest: Option<String> },
    Uri(String),
    Launch { file: String },
    Hide { fields: Vec<String>, hide: bool },
    /// Not run (no JavaScript engine).
    JavaScript(String),
    /// Another action type.
    Other(String),
}

impl FormAction {
    /// Whether the action leaves the form (the app has to decide what to
    /// do with it).
    pub fn is_request(&self) -> bool {
        !matches!(self, FormAction::ResetForm { .. } | FormAction::Hide { .. })
    }
}

/// What pressing a button did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PressOutcome {
    /// Executed here (reset, hide).
    pub performed: Vec<FormAction>,
    /// For the app (submit, import, go to, URI, named, launch, scripts).
    pub requests: Vec<FormAction>,
}

const MAX_CHAIN: usize = 64;

impl EditSession {
    /// The fully qualified name of field node `id` (terminal or not).
    fn node_name(&self, id: Id) -> Option<String> {
        let mut parts = Vec::new();
        let mut cur = Some(id);
        for _ in 0..64 {
            let Some(n) = cur else { break };
            let d = self.get_dict(n)?;
            if let Some(t) = obj_str(self.val(&d, "T").as_ref()) {
                parts.push(t);
            }
            cur = d.get("Parent").and_then(Obj::as_ref_id);
        }
        parts.reverse();
        (!parts.is_empty()).then(|| parts.join("."))
    }

    /// The names an action's `/Fields` (or Hide `/T`) lists.
    fn action_field_names(&self, o: Option<Obj>) -> Vec<String> {
        let list = match o {
            Some(Obj::Array(a)) => a,
            Some(o) => vec![o],
            None => return Vec::new(),
        };
        list.iter()
            .filter_map(|e| match e {
                Obj::Ref(n, g) => self.node_name((*n, *g)),
                other => obj_str(Some(other)),
            })
            .collect()
    }

    fn file_name(&self, o: Option<Obj>) -> String {
        match o {
            Some(Obj::Dict(fs)) => obj_str(self.val(&fs, "UF").or_else(|| self.val(&fs, "F")).as_ref()).unwrap_or_default(),
            Some(o) => obj_str(Some(&o)).unwrap_or_default(),
            None => String::new(),
        }
    }

    fn action_of(&self, a: &Dict) -> FormAction {
        let s = self.val_name(a, "S").map(|s| String::from_utf8_lossy(&s).into_owned()).unwrap_or_default();
        let flags = self.val_num(a, "Flags").unwrap_or(0.0) as u32;
        match s.as_str() {
            "ResetForm" => FormAction::ResetForm { fields: self.action_field_names(self.val(a, "Fields")), exclude: flags & 1 != 0 },
            "ImportData" => FormAction::ImportData { file: self.file_name(self.val(a, "F")) },
            "SubmitForm" => {
                use submit_flags::*;
                let format = if flags & SUBMIT_PDF != 0 {
                    SubmitFormat::Pdf
                } else if flags & XFDF != 0 {
                    SubmitFormat::Xfdf
                } else if flags & EXPORT_HTML != 0 {
                    SubmitFormat::Html
                } else {
                    SubmitFormat::Fdf
                };
                FormAction::SubmitForm(SubmitRequest {
                    url: self.file_name(self.val(a, "F")),
                    flags,
                    format,
                    fields: self.action_field_names(self.val(a, "Fields")),
                    exclude: flags & EXCLUDE != 0,
                    include_empty: flags & INCLUDE_NO_VALUE_FIELDS != 0,
                    include_annotations: flags & INCLUDE_ANNOTATIONS != 0,
                    get_method: flags & GET_METHOD != 0,
                })
            }
            "Named" => FormAction::Named(self.val_name(a, "N").map(|n| String::from_utf8_lossy(&n).into_owned()).unwrap_or_default()),
            "GoTo" => {
                let d = self.val(a, "D");
                match d {
                    Some(Obj::Array(arr)) => {
                        let page = arr.first().and_then(|p| match p {
                            Obj::Ref(n, g) => self.pages.iter().position(|pg| pg.id == (*n, *g)),
                            Obj::Int(i) if *i >= 0 => Some(*i as usize),
                            _ => None,
                        });
                        FormAction::GoTo { page, named: None }
                    }
                    other => FormAction::GoTo { page: None, named: obj_str(other.as_ref()) },
                }
            }
            "GoToR" => FormAction::GoToRemote {
                file: self.file_name(self.val(a, "F")),
                dest: match self.val(a, "D") {
                    Some(Obj::Array(arr)) => arr.first().and_then(Obj::as_f64).map(|p| format!("page {}", p as i64 + 1)),
                    other => obj_str(other.as_ref()),
                },
            },
            "URI" => FormAction::Uri(match self.val(a, "URI") {
                Some(Obj::Str(s)) => String::from_utf8_lossy(&s).into_owned(),
                _ => String::new(),
            }),
            "Launch" => FormAction::Launch { file: self.file_name(self.val(a, "F").or_else(|| self.val(a, "Win"))) },
            "Hide" => FormAction::Hide {
                fields: self.action_field_names(self.val(a, "T")),
                hide: !matches!(self.val(a, "H"), Some(Obj::Bool(false))),
            },
            "JavaScript" => FormAction::JavaScript(a.get("JS").and_then(|js| self.fm_text_or_stream(js)).unwrap_or_default()),
            other => FormAction::Other(other.to_owned()),
        }
    }

    /// `o` and its `/Next` chain.
    fn action_chain(&self, o: &Obj, out: &mut Vec<FormAction>) {
        let mut todo = vec![o.clone()];
        let mut n = 0;
        while let Some(x) = todo.pop() {
            n += 1;
            if n > MAX_CHAIN {
                break;
            }
            let Some(Obj::Dict(a)) = self.resolve(&x) else { continue };
            out.push(self.action_of(&a));
            match self.val(&a, "Next") {
                Some(Obj::Array(next)) => todo.extend(next.into_iter().rev()),
                Some(d @ Obj::Dict(_)) => todo.push(d),
                _ => {}
            }
        }
    }

    /// The actions a push button runs when it is released: its widget's
    /// `/A` (with `/Next`), then `/AA /U` (of the widget, else the field).
    pub fn button_actions(&mut self, field: usize, widget: usize) -> Vec<FormAction> {
        let Some(f) = self.forms().fields.get(field).cloned() else { return Vec::new() };
        let Some(w) = f.widgets.get(widget) else { return Vec::new() };
        let mut out = Vec::new();
        let wd = self.get_dict(w.id).unwrap_or_default();
        let fd = self.get_dict(f.id).unwrap_or_default();
        if let Some(a) = wd.get("A").or_else(|| fd.get("A")).cloned() {
            self.action_chain(&a, &mut out);
        }
        let aa = match self.val(&wd, "AA") {
            Some(Obj::Dict(aa)) if aa.get("U").is_some() => Some(aa),
            _ => match self.val(&fd, "AA") {
                Some(Obj::Dict(aa)) => Some(aa),
                _ => None,
            },
        };
        if let Some(u) = aa.and_then(|aa| aa.get("U").cloned()) {
            self.action_chain(&u, &mut out);
        }
        out
    }

    /// Press push button `widget` of `field`: reset and hide actions are
    /// executed; the others are returned as requests for the app.
    pub fn press_button(&mut self, field: usize, widget: usize) -> Result<PressOutcome, String> {
        let kind = self.forms().fields.get(field).ok_or("no such field")?.kind;
        if kind != FieldKind::PushButton {
            return Err("this field is not a push button".into());
        }
        let mut out = PressOutcome::default();
        for a in self.button_actions(field, widget) {
            match &a {
                FormAction::ResetForm { fields, exclude } => {
                    self.reset_form(fields, *exclude)?;
                    out.performed.push(a);
                }
                FormAction::Hide { fields, hide } => {
                    self.set_fields_hidden(fields, *hide)?;
                    out.performed.push(a);
                }
                _ => out.requests.push(a),
            }
        }
        Ok(out)
    }

    /// Fields selected by an action's list: those named (and below them),
    /// or all but those with `exclude`; an empty list is every field.
    fn selected_fields(&mut self, names: &[String], exclude: bool) -> Vec<usize> {
        let forms = self.forms();
        forms
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| names.is_empty() || names.iter().any(|n| name_matches(&f.name, n)) != exclude)
            .map(|(i, _)| i)
            .collect()
    }

    /// Reset fields to their default values (`/DV`; empty or off without
    /// one). Returns the number of fields that changed.
    pub fn reset_form(&mut self, names: &[String], exclude: bool) -> Result<usize, String> {
        self.check_fill()?;
        let mut n = 0;
        for fi in self.selected_fields(names, exclude) {
            let f = self.forms().fields[fi].clone();
            let dv = f.default_values.clone();
            let changed = match f.kind {
                FieldKind::Text | FieldKind::Combo => self.write_field_values(fi, &[dv.first().map_or("", String::as_str)])?,
                FieldKind::List => {
                    let refs: Vec<&str> = dv.iter().map(String::as_str).collect();
                    self.write_field_values(fi, &refs)?
                }
                FieldKind::CheckBox | FieldKind::Radio => self.write_button_value(fi, dv.first().map_or("Off", String::as_str)).unwrap_or(false),
                FieldKind::PushButton | FieldKind::Signature => false,
            };
            if changed {
                n += 1;
            }
        }
        if n > 0 {
            self.after_value_change(0);
        }
        Ok(n)
    }

    /// Show or hide the widgets of the named fields (the Hide action: the
    /// `Hidden` annotation flag). Returns the number of widgets changed.
    pub fn set_fields_hidden(&mut self, names: &[String], hide: bool) -> Result<usize, String> {
        self.check_fill()?;
        let mut n = 0;
        let targets: Vec<(usize, usize)> = {
            let forms = self.forms();
            forms
                .fields
                .iter()
                .enumerate()
                .filter(|(_, f)| names.iter().any(|x| name_matches(&f.name, x)))
                .flat_map(|(i, f)| (0..f.widgets.len()).map(move |w| (i, w)))
                .collect()
        };
        for (fi, wi) in targets {
            let w = self.forms().fields[fi].widgets[wi].clone();
            let Some(mut d) = self.get_dict(w.id) else { continue };
            let flags = self.val_num(&d, "F").unwrap_or(0.0) as i64;
            let new = if hide { flags | 2 } else { flags & !2 };
            if new == flags {
                continue;
            }
            d.set("F", Obj::Int(new));
            self.put(w.id, Obj::Dict(d));
            if let Some(p) = w.page {
                self.touch(p);
            }
            if let Some(forms) = &mut self.forms {
                forms.fields[fi].widgets[wi].hidden = hide || new & 32 != 0;
            }
            n += 1;
        }
        Ok(n)
    }

    /// The bytes a SubmitForm action would send, and their media type;
    /// built only when the app asks (after the user agreed). Nothing is
    /// sent from here.
    pub fn submit_payload(&mut self, req: &SubmitRequest) -> Result<(Vec<u8>, &'static str), String> {
        let opts = ExportOptions {
            fields: true,
            annotations: req.include_annotations,
            include_empty: req.include_empty,
            only: (!req.fields.is_empty()).then(|| req.fields.clone()),
            exclude: req.exclude,
            ..Default::default()
        };
        Ok(match req.format {
            SubmitFormat::Fdf => (self.export_fdf(&opts), "application/vnd.fdf"),
            SubmitFormat::Xfdf => (self.export_xfdf(&opts).into_bytes(), "application/vnd.adobe.xfdf"),
            SubmitFormat::Html => (form_urlencode(&self.export_field_data(&opts)).into_bytes(), "application/x-www-form-urlencoded"),
            SubmitFormat::Pdf => {
                let mut b = self.base.pdf().data().as_ref().to_vec();
                b.extend_from_slice(&self.update_bytes());
                (b, "application/pdf")
            }
        })
    }

    /// Give a push button widget a normal appearance: background and
    /// border from `/MK` (`/BG`, `/BC`, `/BS /W`), the caption (`/MK /CA`)
    /// centred in the field's font.
    pub(crate) fn make_push_appearance(&mut self, da: Option<&str>, w: &Widget) -> Result<(), String> {
        let wd = self.get_dict(w.id).ok_or("a widget is missing")?;
        let mk = match self.val(&wd, "MK") {
            Some(Obj::Dict(m)) => m,
            _ => Dict::new(),
        };
        let caption = obj_str(self.val(&mk, "CA").as_ref()).unwrap_or_default();
        let da = parse_da(obj_str(self.val(&wd, "DA").as_ref()).as_deref().or(da).unwrap_or("/Helv 0 Tf 0 g"));
        let (bw, bh) = (w.rect[2] - w.rect[0], w.rect[3] - w.rect[1]);
        let border_w = match self.val(&wd, "BS") {
            Some(Obj::Dict(bs)) => self.val_num(&bs, "W").unwrap_or(1.0),
            _ => 1.0,
        };
        let bg = color_ops(self.val(&mk, "BG").as_ref(), false).unwrap_or_else(|| "0.75 g".into());
        let bc = color_ops(self.val(&mk, "BC").as_ref(), true);
        let mut c = String::from("q\n");
        c.push_str(&bg);
        c.push_str("\n0 0 ");
        num(&mut c, bw);
        c.push(' ');
        num(&mut c, bh);
        c.push_str(" re f\n");
        if let Some(bc) = &bc {
            c.push_str(bc);
            c.push('\n');
            num(&mut c, border_w);
            c.push_str(" w ");
            for v in [border_w * 0.5, border_w * 0.5, bw - border_w, bh - border_w] {
                num(&mut c, v);
                c.push(' ');
            }
            c.push_str("re S\n");
        }
        let (std, existing) = self.field_font(&da);
        let mut enc = Encoder::for_texts(&[&caption], std, existing);
        let mut resources = Dict::new();
        if !caption.is_empty() {
            let wid = enc.measure(&caption) / 1000.0;
            let (asc, desc) = enc.metrics();
            let (asc, desc) = (asc / 1000.0, desc / 1000.0);
            let size = if da.size > 0.0 {
                da.size
            } else {
                let by_h = ((bh - 4.0) / (asc + desc)).min(12.0);
                let by_w = if wid > 0.0 { (bw - 6.0) / wid } else { by_h };
                by_h.min(by_w).max(4.0)
            };
            let shown = enc.encode(&crate::font::visual_order(&caption));
            c.push_str("BT /F0 ");
            num(&mut c, size);
            c.push_str(" Tf ");
            c.push_str(&da.color);
            c.push('\n');
            num(&mut c, ((bw - shown.width * size / 1000.0) * 0.5).max(0.0));
            c.push(' ');
            num(&mut c, (bh - size * (asc + desc)) * 0.5 + size * desc);
            c.push_str(" Td\n");
            enc.show(&mut c, &shown);
            c.push_str("ET\n");
            let quiet = self.quiet;
            let mut add = |o: Obj| if quiet { self.add_quiet(o) } else { self.add(o) };
            let font = enc.resource(&mut add);
            resources.set("Font", Obj::Dict(Dict::new().with("F0", font)));
        }
        c.push_str("Q\n");
        let x = crate::annot::form_xobject(Rect::new(0.0, 0.0, bw, bh), None, resources, c);
        let id = if self.quiet { self.add_quiet(x) } else { self.add(x) };
        let mut wd = self.get_dict(w.id).ok_or("a widget is missing")?;
        let mut ap = match self.val(&wd, "AP") {
            Some(Obj::Dict(ap)) => ap,
            _ => Dict::new(),
        };
        ap.set("N", Obj::reference(id));
        wd.set("AP", Obj::Dict(ap));
        if self.quiet {
            self.put_quiet(w.id, Obj::Dict(wd));
        } else {
            self.put(w.id, Obj::Dict(wd));
        }
        Ok(())
    }
}

/// `name=value&...`, UTF-8, percent-encoded (several values: the name
/// repeated).
fn form_urlencode(data: &[FieldData]) -> String {
    fn enc(s: &str, out: &mut String) {
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
    }
    let mut out = String::new();
    for d in data {
        let values: Vec<&str> = if d.values.is_empty() { vec![""] } else { d.values.iter().map(String::as_str).collect() };
        for v in values {
            if !out.is_empty() {
                out.push('&');
            }
            enc(&d.name, &mut out);
            out.push('=');
            enc(v, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urlencodes_croatian() {
        let d = vec![FieldData { name: "ime grad".into(), values: vec!["Čakovec & Đ".into()], state: false }];
        assert_eq!(form_urlencode(&d), "ime+grad=%C4%8Cakovec+%26+%C4%90");
    }
}
