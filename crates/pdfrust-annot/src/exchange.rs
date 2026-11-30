//! Form data and annotations as they are exchanged (FDF, XFDF, CSV): what
//! is exported from a session and what an import brings into one. Field
//! values go through the normal set-value path (appearances are made
//! again, calculations run once afterwards); annotations are created with
//! their own appearances. FDF (`fdf.rs`) and XFDF (`xfdf.rs`) read and
//! write these structures.

use std::collections::HashMap;

use crate::form::{flags, FieldKind};
use crate::incr::pdf_date_now;
use crate::obj::{decode_text, Dict, Id, Obj};
use crate::session::EditSession;

/// The value of one field.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FieldData {
    /// Fully qualified name (`parent.child`).
    pub name: String,
    /// The value; several for a list box with more than one selection;
    /// none when the field is empty.
    pub values: Vec<String>,
    /// The value is the name of a button state (an FDF name, not a string).
    pub state: bool,
}

/// A popup of an exchanged annotation.
#[derive(Debug, Clone, PartialEq)]
pub struct XPopup {
    /// User space.
    pub rect: [f64; 4],
    pub open: bool,
}

/// An annotation as exchanged (coordinates in the page's user space).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct XAnnot {
    /// `Text`, `FreeText`, `Line`, `Square`, `Circle`, `Polygon`,
    /// `PolyLine`, `Highlight`, `Underline`, `Squiggly`, `StrikeOut`,
    /// `Ink`, `Stamp`, `Caret`.
    pub subtype: String,
    /// Page index (0-based).
    pub page: usize,
    pub rect: [f64; 4],
    /// `/NM` (unique name; replies refer to it).
    pub name: String,
    /// `/T`.
    pub author: Option<String>,
    pub contents: Option<String>,
    /// `/RC` (XHTML).
    pub rich_contents: Option<String>,
    pub subject: Option<String>,
    /// `/M` (a PDF date string).
    pub modified: Option<String>,
    pub created: Option<String>,
    /// `/C`: 0, 1, 3 or 4 components.
    pub color: Option<Vec<f64>>,
    /// `/IC`.
    pub interior: Option<Vec<f64>>,
    /// `/CA`.
    pub opacity: Option<f64>,
    /// `/F`.
    pub flags: u32,
    /// `/BS /W` (or `/Border`).
    pub border_width: Option<f64>,
    pub dash: Option<Vec<f64>>,
    /// `/Name`: a note's icon, a stamp's name.
    pub icon: Option<String>,
    pub open: bool,
    /// `/QuadPoints`, 8 numbers per quadrilateral.
    pub quads: Vec<f64>,
    /// `/InkList`.
    pub ink: Vec<Vec<f64>>,
    /// `/Vertices`.
    pub vertices: Vec<f64>,
    /// `/L`.
    pub line: Option<[f64; 4]>,
    /// `/LE`.
    pub line_endings: Option<(String, String)>,
    /// Free text: `/DA`.
    pub da: Option<String>,
    /// Free text: `/Q`.
    pub align: u8,
    /// The `/NM` of the annotation this one replies to (`/IRT`).
    pub in_reply_to: Option<String>,
    /// `/RT`: `R` (reply) or `Group`.
    pub reply_type: Option<String>,
    pub state: Option<String>,
    pub state_model: Option<String>,
    pub popup: Option<XPopup>,
}

/// The annotation types exported and imported.
pub const EXCHANGED_TYPES: [&str; 14] = [
    "Text", "FreeText", "Line", "Square", "Circle", "Polygon", "PolyLine", "Highlight", "Underline", "Squiggly", "StrikeOut", "Ink", "Stamp", "Caret",
];

/// What to export.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportOptions {
    pub fields: bool,
    pub annotations: bool,
    /// Password fields' values (never without this).
    pub include_passwords: bool,
    /// Fields without a value (as empty values).
    pub include_empty: bool,
    /// Fields marked `NoExport`.
    pub include_no_export: bool,
    /// Only these fields (fully qualified names; a parent name stands for
    /// the fields below it), or all but these with `exclude`.
    pub only: Option<Vec<String>>,
    pub exclude: bool,
    /// Annotations of these pages only.
    pub pages: Option<Vec<usize>>,
    /// The document's file name (FDF `/F`, XFDF `<f href>`).
    pub file_name: Option<String>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            fields: true,
            annotations: true,
            include_passwords: false,
            include_empty: true,
            include_no_export: false,
            only: None,
            exclude: false,
            pages: None,
            file_name: None,
        }
    }
}

/// What an import did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ImportReport {
    /// Fields whose value changed.
    pub fields_set: usize,
    /// Fields that had the value already.
    pub fields_unchanged: usize,
    /// Names in the data the form has no field for.
    pub unknown_fields: Vec<String>,
    /// (field, why) for values that were not set.
    pub rejected: Vec<(String, String)>,
    pub annotations_added: usize,
    /// Annotations that replaced one with the same `/NM`.
    pub annotations_replaced: usize,
    /// Why annotations were not imported (a page out of range, ...).
    pub annotations_skipped: Vec<String>,
}

/// Whether `name` is `pattern` or below it.
pub(crate) fn name_matches(name: &str, pattern: &str) -> bool {
    name == pattern || name.strip_prefix(pattern).is_some_and(|r| r.starts_with('.'))
}

fn nums_of(o: Option<Obj>, resolve: &dyn Fn(&Obj) -> Option<Obj>) -> Vec<f64> {
    match o {
        Some(Obj::Array(a)) => a.iter().filter_map(|x| resolve(x).and_then(|x| x.as_f64())).collect(),
        _ => Vec::new(),
    }
}

/// An exchanged annotation from an annotation dictionary (of the document
/// or of an FDF file). `nm_of` gives the `/NM` of an annotation `/IRT`
/// refers to. `None` for types that are not exchanged.
pub(crate) fn xannot_from_dict(
    d: &Dict,
    page: usize,
    resolve: &dyn Fn(&Obj) -> Option<Obj>,
    nm_of: &dyn Fn(&Obj) -> Option<String>,
    fallback_name: String,
) -> Option<XAnnot> {
    let get = |k: &str| d.get(k).and_then(|v| resolve(v)).filter(|v| !matches!(v, Obj::Null));
    let text = |k: &str| match get(k) {
        Some(Obj::Str(s)) => Some(decode_text(&s)),
        _ => None,
    };
    let name = |k: &str| match get(k) {
        Some(Obj::Name(n)) => Some(String::from_utf8_lossy(&n).into_owned()),
        _ => None,
    };
    let subtype = name("Subtype")?;
    if !EXCHANGED_TYPES.contains(&subtype.as_str()) {
        return None;
    }
    let r = nums_of(get("Rect"), resolve);
    if r.len() != 4 {
        return None;
    }
    let rect = [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])];
    let colors = |k: &str| {
        let v = nums_of(get(k), resolve);
        matches!(v.len(), 1 | 3 | 4).then_some(v)
    };
    let mut border_width = None;
    let mut dash = None;
    if let Some(Obj::Dict(bs)) = get("BS") {
        border_width = bs.get("W").and_then(|w| resolve(w)).and_then(|w| w.as_f64());
        let dv = nums_of(bs.get("D").and_then(|x| resolve(x)), resolve);
        if !dv.is_empty() && bs.name("S") == Some(b"D") {
            dash = Some(dv);
        }
    } else {
        let b = nums_of(get("Border"), resolve);
        if b.len() >= 3 {
            border_width = Some(b[2]);
        }
    }
    let ink = match get("InkList") {
        Some(Obj::Array(a)) => a.iter().map(|s| nums_of(resolve(s), resolve)).filter(|s| s.len() >= 2).collect(),
        _ => Vec::new(),
    };
    let l = nums_of(get("L"), resolve);
    let line_endings = match get("LE") {
        Some(Obj::Array(a)) if a.len() == 2 => {
            let n = |o: &Obj| match resolve(o) {
                Some(Obj::Name(n)) => String::from_utf8_lossy(&n).into_owned(),
                _ => "None".into(),
            };
            Some((n(&a[0]), n(&a[1])))
        }
        _ => None,
    };
    let popup = match d.get("Popup").and_then(|p| resolve(p)) {
        Some(Obj::Dict(p)) => {
            let pr = nums_of(p.get("Rect").and_then(|x| resolve(x)), resolve);
            (pr.len() == 4).then(|| XPopup {
                rect: [pr[0].min(pr[2]), pr[1].min(pr[3]), pr[0].max(pr[2]), pr[1].max(pr[3])],
                open: matches!(p.get("Open").and_then(|x| resolve(x)), Some(Obj::Bool(true))),
            })
        }
        _ => None,
    };
    let rc = match get("RC") {
        Some(Obj::Str(s)) => Some(decode_text(&s)),
        Some(Obj::Stream(_, data)) => Some(decode_text(&data)),
        _ => None,
    };
    Some(XAnnot {
        subtype,
        page,
        rect,
        name: text("NM").filter(|s| !s.is_empty()).unwrap_or(fallback_name),
        author: text("T"),
        contents: text("Contents"),
        rich_contents: rc,
        subject: text("Subj"),
        modified: text("M"),
        created: text("CreationDate"),
        color: colors("C"),
        interior: colors("IC"),
        opacity: get("CA").and_then(|v| v.as_f64()),
        flags: get("F").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0) as u32,
        border_width,
        dash,
        icon: name("Name"),
        open: matches!(get("Open"), Some(Obj::Bool(true))),
        quads: nums_of(get("QuadPoints"), resolve),
        ink,
        vertices: nums_of(get("Vertices"), resolve),
        line: (l.len() == 4).then(|| [l[0], l[1], l[2], l[3]]),
        line_endings,
        da: text("DA"),
        align: get("Q").and_then(|v| v.as_f64()).unwrap_or(0.0).clamp(0.0, 2.0) as u8,
        in_reply_to: d.get("IRT").and_then(nm_of),
        reply_type: name("RT"),
        state: text("State"),
        state_model: text("StateModel"),
        popup,
    })
}

/// The annotation dictionary of `a` (without `/P`, `/AP`, `/Popup` and
/// `/IRT`, which depend on where it is written).
pub(crate) fn xannot_dict(a: &XAnnot) -> Dict {
    let mut d = Dict::new()
        .with("Type", Obj::name("Annot"))
        .with("Subtype", Obj::name(&a.subtype))
        .with("Rect", Obj::nums(&a.rect))
        .with("NM", Obj::text(&a.name))
        .with("F", Obj::Int(a.flags as i64));
    let txt = |d: &mut Dict, k: &str, v: &Option<String>| {
        if let Some(v) = v {
            d.set(k, Obj::text(v));
        }
    };
    txt(&mut d, "T", &a.author);
    txt(&mut d, "Contents", &a.contents.as_ref().map(|c| crate::font::nfc(c)));
    txt(&mut d, "RC", &a.rich_contents);
    txt(&mut d, "Subj", &a.subject);
    txt(&mut d, "M", &a.modified);
    txt(&mut d, "CreationDate", &a.created);
    txt(&mut d, "DA", &a.da);
    txt(&mut d, "State", &a.state);
    txt(&mut d, "StateModel", &a.state_model);
    if let Some(c) = &a.color {
        d.set("C", Obj::nums(c));
    }
    if let Some(c) = &a.interior {
        d.set("IC", Obj::nums(c));
    }
    if let Some(o) = a.opacity {
        d.set("CA", Obj::num(o));
    }
    if a.border_width.is_some() || a.dash.is_some() {
        let mut bs = Dict::new().with("W", Obj::num(a.border_width.unwrap_or(1.0)));
        if let Some(dash) = &a.dash {
            bs.set("S", Obj::name("D"));
            bs.set("D", Obj::nums(dash));
        }
        d.set("BS", Obj::Dict(bs));
    }
    if let Some(n) = &a.icon {
        d.set("Name", Obj::name(n));
    }
    if a.subtype == "Text" || a.open {
        d.set("Open", Obj::Bool(a.open));
    }
    if !a.quads.is_empty() {
        d.set("QuadPoints", Obj::nums(&a.quads));
    }
    if !a.ink.is_empty() {
        d.set("InkList", Obj::Array(a.ink.iter().map(|s| Obj::nums(s)).collect()));
    }
    if !a.vertices.is_empty() {
        d.set("Vertices", Obj::nums(&a.vertices));
    }
    if let Some(l) = a.line {
        d.set("L", Obj::nums(&l));
    }
    if let Some((s, e)) = &a.line_endings {
        d.set("LE", Obj::Array(vec![Obj::name(s), Obj::name(e)]));
    }
    if a.subtype == "FreeText" && a.align != 0 {
        d.set("Q", Obj::Int(a.align as i64));
    }
    if let Some(rt) = &a.reply_type {
        d.set("RT", Obj::name(rt));
    }
    d
}

/// A popup annotation dictionary for `popup` of `parent`.
pub(crate) fn popup_dict(popup: &XPopup, parent: Obj) -> Dict {
    Dict::new()
        .with("Type", Obj::name("Annot"))
        .with("Subtype", Obj::name("Popup"))
        .with("Rect", Obj::nums(&popup.rect))
        .with("Parent", parent)
        .with("Open", Obj::Bool(popup.open))
        .with("F", Obj::Int(crate::annot_flags::NO_ZOOM | crate::annot_flags::NO_ROTATE))
}

impl EditSession {
    /// The field values to export (see [`ExportOptions`]).
    pub fn export_field_data(&mut self, opts: &ExportOptions) -> Vec<FieldData> {
        let fields = self.forms().fields.clone();
        let mut out = Vec::new();
        for f in &fields {
            if matches!(f.kind, FieldKind::PushButton | FieldKind::Signature) {
                continue;
            }
            if let Some(only) = &opts.only {
                let listed = only.iter().any(|p| name_matches(&f.name, p));
                if listed == opts.exclude {
                    continue;
                }
            }
            if f.flags & flags::NO_EXPORT != 0 && !opts.include_no_export {
                continue;
            }
            if f.password() && !opts.include_passwords {
                continue;
            }
            let data = match f.kind {
                FieldKind::CheckBox | FieldKind::Radio => {
                    let on = f.value != "Off" && !f.value.is_empty();
                    match (on, f.options.is_empty()) {
                        (false, _) => FieldData { name: f.name.clone(), values: vec!["Off".into()], state: true },
                        (true, true) => FieldData { name: f.name.clone(), values: vec![f.value.clone()], state: true },
                        // With /Opt: the export value of the widget that is on.
                        (true, false) => {
                            let w = (0..f.widgets.len()).find(|&w| f.widgets[w].on_state.as_deref() == Some(f.value.as_bytes()));
                            match w.and_then(|w| f.export_value(w)) {
                                Some(e) => FieldData { name: f.name.clone(), values: vec![e], state: false },
                                None => FieldData { name: f.name.clone(), values: vec![f.value.clone()], state: true },
                            }
                        }
                    }
                }
                FieldKind::List => {
                    let v = if f.values.is_empty() && !f.value.is_empty() { vec![f.value.clone()] } else { f.values.clone() };
                    FieldData { name: f.name.clone(), values: v, state: false }
                }
                _ => FieldData {
                    name: f.name.clone(),
                    values: if f.value.is_empty() { Vec::new() } else { vec![f.value.clone()] },
                    state: false,
                },
            };
            if data.values.is_empty() && !opts.include_empty {
                continue;
            }
            out.push(data);
        }
        out
    }

    /// Set field values from exchanged data, through the normal set-value
    /// path (read-only fields too, as other readers' imports do; push
    /// buttons and signatures are not set). Calculations run once at the
    /// end.
    pub fn import_field_data(&mut self, data: &[FieldData]) -> ImportReport {
        let mut rep = ImportReport::default();
        if let Err(e) = self.check_fill() {
            rep.rejected.extend(data.iter().map(|d| (d.name.clone(), e.clone())));
            return rep;
        }
        let mut changed_any = None;
        for d in data {
            let Some(fi) = self.field_by_name(&d.name) else {
                rep.unknown_fields.push(d.name.clone());
                continue;
            };
            let f = self.forms().fields[fi].clone();
            let r = match f.kind {
                FieldKind::Text | FieldKind::Combo => {
                    let v = d.values.first().cloned().unwrap_or_default();
                    self.write_field_values(fi, &[&v])
                }
                FieldKind::List => {
                    let mut v: Vec<String> = d.values.clone();
                    if f.multi_select() && v.len() == 1 && v[0].contains('\n') {
                        v = v[0].split('\n').map(|s| s.trim_end_matches('\r').to_owned()).collect();
                    }
                    let refs: Vec<&str> = v.iter().map(String::as_str).collect();
                    self.write_field_values(fi, &refs)
                }
                FieldKind::CheckBox | FieldKind::Radio => {
                    let v = d.values.first().cloned().unwrap_or_default();
                    self.write_button_value(fi, &v)
                }
                FieldKind::PushButton | FieldKind::Signature => Err("this kind of field does not take a value".into()),
            };
            match r {
                Ok(true) => {
                    rep.fields_set += 1;
                    changed_any = Some(fi);
                }
                Ok(false) => rep.fields_unchanged += 1,
                Err(e) => rep.rejected.push((d.name.clone(), e)),
            }
        }
        if let Some(fi) = changed_any {
            self.after_value_change(fi);
        }
        rep
    }

    fn annot_nm(&self, o: &Obj) -> Option<String> {
        let id = o.as_ref_id();
        match self.resolve(o) {
            Some(Obj::Dict(d)) => match d.get("NM").and_then(|v| self.resolve(v)) {
                Some(Obj::Str(s)) if !s.is_empty() => Some(decode_text(&s)),
                _ => id.map(|id| format!("pdfrust-obj-{}-{}", id.0, id.1)),
            },
            _ => None,
        }
    }

    /// The annotations to export: the exchanged types (see
    /// [`EXCHANGED_TYPES`]), with their popups and replies.
    pub fn export_annotations(&self, opts: &ExportOptions) -> Vec<XAnnot> {
        let mut out = Vec::new();
        for page in 0..self.pages.len() {
            if opts.pages.as_ref().is_some_and(|p| !p.contains(&page)) {
                continue;
            }
            for (i, entry) in self.page_annots(page).iter().enumerate() {
                let Some(Obj::Dict(d)) = self.resolve(entry) else { continue };
                let fallback = match entry.as_ref_id() {
                    Some(id) => format!("pdfrust-obj-{}-{}", id.0, id.1),
                    None => format!("pdfrust-p{page}-{i}"),
                };
                let resolve = |o: &Obj| self.resolve(o);
                let nm = |o: &Obj| self.annot_nm(o);
                if let Some(a) = xannot_from_dict(&d, page, &resolve, &nm, fallback) {
                    out.push(a);
                }
            }
        }
        out
    }

    /// Existing annotations by `/NM`: (page, object).
    fn annots_by_name(&self) -> HashMap<String, (usize, Id)> {
        let mut m = HashMap::new();
        for page in 0..self.pages.len() {
            for e in self.page_annots(page) {
                let Some(id) = e.as_ref_id() else { continue };
                if let Some(nm) = self.annot_nm(&e) {
                    m.entry(nm).or_insert((page, id));
                }
            }
        }
        m
    }

    /// Create annotations from exchanged data, each with its appearance and
    /// popup. Pages are matched by index (an annotation for a page the
    /// document does not have is skipped and reported). An annotation with
    /// the `/NM` of one on the same page replaces it. Replies (`/IRT`) are
    /// linked by name, also to annotations already in the document.
    pub fn import_annotations(&mut self, annots: &[XAnnot]) -> ImportReport {
        let mut rep = ImportReport::default();
        if let Err(e) = self.check_annotate() {
            rep.annotations_skipped.push(e);
            return rep;
        }
        let mut names = self.annots_by_name();
        let mut made: Vec<(Id, &XAnnot)> = Vec::new();
        for a in annots {
            if a.page >= self.pages.len() {
                rep.annotations_skipped
                    .push(format!("{} \"{}\": page {} is out of range (the document has {})", a.subtype, a.name, a.page + 1, self.pages.len()));
                continue;
            }
            if !EXCHANGED_TYPES.contains(&a.subtype.as_str()) {
                rep.annotations_skipped.push(format!("{} \"{}\": this annotation type is not imported", a.subtype, a.name));
                continue;
            }
            let mut a2 = a.clone();
            if a2.name.is_empty() {
                self.seq += 1;
                a2.name = format!("pdfrust-{}-{}", pdf_date_now().trim_start_matches("D:"), self.seq);
            }
            let page = a2.page;
            let mut d = xannot_dict(&a2);
            d.set("P", Obj::reference(self.pages[page].id));
            if d.get("M").is_none() {
                d.set("M", Obj::text(&pdf_date_now()));
            }
            if let Some(ap) = crate::appear::appearance(&a2) {
                let mut add = |o: Obj| self.add(o);
                let x = ap.finish(&mut add);
                let ap_id = self.add(x);
                d.set("AP", Obj::Dict(Dict::new().with("N", Obj::reference(ap_id))));
            }
            let existing = names.get(&a2.name).copied().filter(|(p, _)| *p == page);
            let mut annots_now = self.page_annots(page);
            let id = match existing {
                Some((_, id)) => {
                    // Replace in place; its old popup goes.
                    if let Some(old_popup) = self.get_dict(id).and_then(|o| o.get("Popup").and_then(Obj::as_ref_id)) {
                        annots_now.retain(|e| e.as_ref_id() != Some(old_popup));
                    }
                    self.put(id, Obj::Dict(d));
                    rep.annotations_replaced += 1;
                    id
                }
                None => {
                    let id = self.add(Obj::Dict(d));
                    annots_now.push(Obj::reference(id));
                    rep.annotations_added += 1;
                    id
                }
            };
            if let Some(p) = &a2.popup {
                let pid = self.add(Obj::Dict(popup_dict(p, Obj::reference(id))));
                let mut dd = self.get_dict(id).unwrap_or_default();
                dd.set("Popup", Obj::reference(pid));
                self.put(id, Obj::Dict(dd));
                let at = annots_now.iter().position(|e| e.as_ref_id() == Some(id)).map_or(annots_now.len(), |i| i + 1);
                annots_now.insert(at, Obj::reference(pid));
            }
            self.set_page_annots(page, annots_now);
            names.insert(a2.name.clone(), (page, id));
            made.push((id, a));
        }
        // Replies, once every annotation has its object.
        for (id, a) in made {
            let Some(parent) = &a.in_reply_to else { continue };
            match names.get(parent) {
                Some((_, pid)) if *pid != id => {
                    let mut d = self.get_dict(id).unwrap_or_default();
                    d.set("IRT", Obj::reference(*pid));
                    self.put(id, Obj::Dict(d));
                }
                _ => rep.annotations_skipped.push(format!("reply \"{}\": the annotation it replies to (\"{parent}\") is missing", a.name)),
            }
        }
        rep
    }

    // ---------------------------------------------------------------- CSV

    /// The field values as CSV (or TSV with `delimiter` `\t`): a header row
    /// of field names and one row of values (several selections of a list
    /// on lines of their own within the cell).
    pub fn export_csv(&mut self, opts: &ExportOptions, delimiter: char) -> String {
        let data = self.export_field_data(opts);
        let mut out = String::new();
        let cell = |s: &str, out: &mut String| {
            let quote = s.contains(delimiter) || s.contains('"') || s.contains('\n') || s.contains('\r') || s.starts_with(' ') || s.ends_with(' ');
            if quote {
                out.push('"');
                out.push_str(&s.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(s);
            }
        };
        for (i, d) in data.iter().enumerate() {
            if i > 0 {
                out.push(delimiter);
            }
            cell(&d.name, &mut out);
        }
        out.push_str("\r\n");
        for (i, d) in data.iter().enumerate() {
            if i > 0 {
                out.push(delimiter);
            }
            let v = if d.state && d.values.first().is_some_and(|v| v == "Off") { String::from("Off") } else { d.values.join("\n") };
            cell(&v, &mut out);
        }
        out.push_str("\r\n");
        out
    }

    /// Set field values from CSV/TSV: the header row has the field names,
    /// `row` (0 = the first after the header) the values. The delimiter is
    /// found from the header when `None` (tab, semicolon or comma).
    pub fn import_csv(&mut self, text: &str, delimiter: Option<char>, row: usize) -> Result<ImportReport, String> {
        let rows = parse_csv(text, delimiter)?;
        let header = rows.first().ok_or("the file is empty")?;
        let values = rows.get(row + 1).ok_or_else(|| format!("the file has no row {}", row + 1))?;
        let data: Vec<FieldData> = header
            .iter()
            .enumerate()
            .filter(|(_, n)| !n.trim().is_empty())
            .map(|(i, n)| {
                let v = values.get(i).cloned().unwrap_or_default();
                FieldData { name: n.trim().to_owned(), values: if v.is_empty() { Vec::new() } else { vec![v] }, state: false }
            })
            .collect();
        Ok(self.import_field_data(&data))
    }
}

const MAX_CSV: usize = 16 << 20;
const MAX_CSV_CELLS: usize = 2_000_000;

/// Rows of CSV/TSV (RFC 4180 quoting; CRLF or LF; a byte order mark is
/// skipped).
pub fn parse_csv(text: &str, delimiter: Option<char>) -> Result<Vec<Vec<String>>, String> {
    if text.len() > MAX_CSV {
        return Err("the file is too large".into());
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let delim = delimiter.unwrap_or_else(|| {
        let first = text.lines().next().unwrap_or("");
        if first.contains('\t') {
            '\t'
        } else if first.matches(';').count() > first.matches(',').count() {
            ';'
        } else {
            ','
        }
    });
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut cells = 0usize;
    let mut it = text.chars().peekable();
    let mut at_start = true;
    while let Some(c) = it.next() {
        if quoted {
            if c == '"' {
                if it.peek() == Some(&'"') {
                    it.next();
                    cell.push('"');
                } else {
                    quoted = false;
                }
            } else {
                cell.push(c);
            }
            continue;
        }
        match c {
            '"' if at_start => {
                quoted = true;
                at_start = false;
            }
            c if c == delim => {
                row.push(std::mem::take(&mut cell));
                at_start = true;
                cells += 1;
            }
            '\r' if it.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                at_start = true;
                cells += 1;
            }
            c => {
                cell.push(c);
                at_start = false;
            }
        }
        if cells > MAX_CSV_CELLS {
            return Err("the file has too many cells".into());
        }
    }
    if quoted {
        return Err("a quoted cell is not closed".into());
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    Ok(rows)
}

/// The fields of `data` as a tree of partial names (for FDF `/Kids` and
/// XFDF nested `<field>`s).
pub(crate) struct NameTree<'a> {
    pub partial: String,
    pub value: Option<&'a FieldData>,
    pub kids: Vec<NameTree<'a>>,
}

pub(crate) fn name_tree(data: &[FieldData]) -> Vec<NameTree<'_>> {
    let mut roots: Vec<NameTree<'_>> = Vec::new();
    for d in data {
        let parts: Vec<&str> = d.name.split('.').collect();
        let mut level = &mut roots;
        for (i, p) in parts.iter().enumerate() {
            let pos = match level.iter().position(|n| n.partial == *p) {
                Some(k) => k,
                None => {
                    level.push(NameTree { partial: (*p).to_owned(), value: None, kids: Vec::new() });
                    level.len() - 1
                }
            };
            if i + 1 == parts.len() {
                level[pos].value = Some(d);
            }
            level = &mut level[pos].kids;
        }
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_round_trip() {
        let rows = parse_csv("\u{feff}a;b;\"c;d\"\r\n1;\"x \"\"q\"\"\nline\";čćđšž\r\n", None).unwrap();
        assert_eq!(rows, vec![vec!["a", "b", "c;d"], vec!["1", "x \"q\"\nline", "čćđšž"]]);
        assert_eq!(parse_csv("a\tb\n1\t2", None).unwrap()[1], vec!["1", "2"]);
        assert!(parse_csv("\"open", None).is_err());
    }

    #[test]
    fn names_form_a_tree() {
        let d = vec![
            FieldData { name: "a.b".into(), values: vec!["1".into()], state: false },
            FieldData { name: "a.c".into(), values: vec![], state: false },
            FieldData { name: "x".into(), values: vec![], state: false },
        ];
        let t = name_tree(&d);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].kids.len(), 2);
        assert!(t[0].value.is_none() && t[0].kids[0].value.is_some());
        assert!(name_matches("a.b", "a") && !name_matches("ab", "a"));
    }
}
