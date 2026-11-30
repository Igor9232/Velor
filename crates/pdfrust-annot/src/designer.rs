//! The form designer: making fields with their widgets (text, multi-line
//! text, check box, radio group, combo and list box, push button,
//! signature), renaming, moving and resizing, deleting, tab order, and
//! duplicating a widget onto other pages. `/AcroForm` is kept up to date
//! (`/Fields`, `/DR` fonts, `/DA`, `/SigFlags` for signature fields) and
//! every widget gets an appearance.

use pdfrust_core::kurbo::Rect;

use crate::form::{flags, num, obj_str, parse_da, FieldKind};
use crate::obj::{Dict, Id, Obj};
use crate::session::EditSession;

/// What kind of field to make.
#[derive(Debug, Clone, PartialEq)]
pub enum NewFieldKind {
    Text { multiline: bool, password: bool, comb: bool, max_len: Option<usize>, file_select: bool },
    /// `export`: the "on" state (and value) of the box.
    CheckBox { export: String },
    /// One button of the radio group named by the field; the group is made
    /// with the first button, later ones are added to it.
    Radio { export: String },
    /// (export value, shown text).
    Combo { options: Vec<(String, String)>, editable: bool },
    List { options: Vec<(String, String)>, multi_select: bool },
    PushButton { caption: String },
    Signature,
}

/// A field to make (see [`EditSession::add_field`]).
#[derive(Debug, Clone, PartialEq)]
pub struct NewField {
    /// Fully qualified name (`parent.child` makes or uses the parent).
    pub name: String,
    pub kind: NewFieldKind,
    pub page: usize,
    /// User space.
    pub rect: [f64; 4],
    pub tooltip: Option<String>,
    pub value: Option<String>,
    pub default_value: Option<String>,
    /// A form font resource: `Helv`, `HeBo`, `TiRo`, `TiBo`, `Cour`,
    /// `CoBo` (added to `/DR` when missing).
    pub font: String,
    /// 0: automatic.
    pub font_size: f64,
    pub text_color: [f32; 3],
    pub border_color: Option<[f32; 3]>,
    pub background: Option<[f32; 3]>,
    pub border_width: f64,
    /// 0 left, 1 centre, 2 right.
    pub align: u8,
    /// More field flags (`field_flags::REQUIRED`, `READ_ONLY`, ...).
    pub flags: u32,
    pub hidden: bool,
}

impl NewField {
    pub fn new(name: &str, kind: NewFieldKind, page: usize, rect: [f64; 4]) -> Self {
        NewField {
            name: name.to_owned(),
            kind,
            page,
            rect,
            tooltip: None,
            value: None,
            default_value: None,
            font: "Helv".into(),
            font_size: 0.0,
            text_color: [0.0; 3],
            border_color: Some([0.0; 3]),
            background: None,
            border_width: 1.0,
            align: 0,
            flags: 0,
            hidden: false,
        }
    }
}

/// Changes to an existing field's properties (see
/// [`EditSession::edit_field`]). `None` leaves a property as it is; for
/// the `Option<Option<_>>` ones `Some(None)` removes it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FieldEdit {
    pub tooltip: Option<Option<String>>,
    /// Text and choice fields: a text; check boxes and radio buttons: an
    /// export value (state name).
    pub default_value: Option<Option<String>>,
    /// Choice fields: (export value, shown text).
    pub options: Option<Vec<(String, String)>>,
    /// A form font resource (`Helv`, `HeBo`, `TiRo`, `TiBo`, `Cour`,
    /// `CoBo`, or one the form's `/DR` has).
    pub font: Option<String>,
    /// 0: automatic.
    pub font_size: Option<f64>,
    pub text_color: Option<[f32; 3]>,
    /// 0 left, 1 centre, 2 right.
    pub align: Option<u8>,
    pub required: Option<bool>,
    pub read_only: Option<bool>,
    /// Text fields only.
    pub multiline: Option<bool>,
    /// Text fields only.
    pub password: Option<bool>,
    pub border_color: Option<Option<[f32; 3]>>,
    pub background: Option<Option<[f32; 3]>>,
    pub border_width: Option<f64>,
    /// Text fields only (a longer value is cut).
    pub max_len: Option<Option<usize>>,
    /// Check boxes and radio buttons: the export value of each widget, in
    /// the field's widget order (fewer: the others keep theirs).
    pub export_values: Option<Vec<String>>,
    /// Push buttons: the caption.
    pub caption: Option<String>,
}

impl FieldEdit {
    /// Whether the change needs check box and radio button appearances
    /// drawn again.
    fn changes_button_look(&self) -> bool {
        self.border_color.is_some() || self.background.is_some() || self.border_width.is_some() || self.text_color.is_some() || self.font_size.is_some()
    }
}

/// The fill colour of a `/DA` as RGB (black when it is not grey or RGB).
fn da_rgb(color: &str) -> [f32; 3] {
    let v: Vec<f32> = color.split_whitespace().filter_map(|t| t.parse::<f32>().ok()).collect();
    match (v.len(), color.trim_end().chars().last()) {
        (1, Some('g')) => [v[0]; 3],
        (3, Some('g')) => [v[0], v[1], v[2]],
        (4, Some('k')) => {
            let k = 1.0 - v[3];
            [(1.0 - v[0]) * k, (1.0 - v[1]) * k, (1.0 - v[2]) * k]
        }
        _ => [0.0; 3],
    }
}

fn color(c: [f32; 3]) -> Obj {
    Obj::Array(c.iter().map(|&v| Obj::num((v as f64 * 1000.0).round() / 1000.0)).collect())
}

fn std_font_dict(res: &str) -> Option<Dict> {
    let base = match res {
        "Helv" => "Helvetica",
        "HeBo" => "Helvetica-Bold",
        "HeOb" => "Helvetica-Oblique",
        "TiRo" => "Times-Roman",
        "TiBo" => "Times-Bold",
        "TiIt" => "Times-Italic",
        "Cour" => "Courier",
        "CoBo" => "Courier-Bold",
        "ZaDb" => "ZapfDingbats",
        _ => return None,
    };
    let mut d = Dict::new().with("Type", Obj::name("Font")).with("Subtype", Obj::name("Type1")).with("BaseFont", Obj::name(base));
    if res != "ZaDb" {
        d.set("Encoding", Obj::name("WinAnsiEncoding"));
    }
    Some(d)
}

/// Entries of a merged field/widget dictionary that belong to the field.
const FIELD_KEYS: [&str; 13] = ["FT", "T", "TU", "TM", "Ff", "V", "DV", "Opt", "MaxLen", "TI", "I", "Kids", "Lock"];

impl EditSession {
    /// The form dictionary, made when the document has none; with the
    /// fonts `fonts` in `/DR`. Returns its object (it is made indirect).
    fn ensure_acro_form(&mut self, fonts: &[&str]) -> Result<Id, String> {
        let root = self.trailer.root;
        let mut catalog = self.get_dict(root).ok_or("the catalog is missing")?;
        let (id, mut af) = match catalog.get("AcroForm").cloned() {
            Some(Obj::Ref(n, g)) => ((n, g), self.get_dict((n, g)).unwrap_or_default()),
            Some(Obj::Dict(d)) => {
                let id = self.add(Obj::Dict(d.clone()));
                catalog.set("AcroForm", Obj::reference(id));
                self.put(root, Obj::Dict(catalog.clone()));
                (id, d)
            }
            _ => {
                let id = self.add(Obj::Dict(Dict::new()));
                catalog.set("AcroForm", Obj::reference(id));
                self.put(root, Obj::Dict(catalog.clone()));
                (id, Dict::new())
            }
        };
        if !matches!(self.val(&af, "Fields"), Some(Obj::Array(_))) {
            af.set("Fields", Obj::Array(Vec::new()));
        }
        if af.get("DA").is_none() {
            af.set("DA", Obj::text("/Helv 0 Tf 0 g"));
        }
        let mut dr = match self.val(&af, "DR") {
            Some(Obj::Dict(d)) => d,
            _ => Dict::new(),
        };
        let mut font = match self.val(&dr, "Font") {
            Some(Obj::Dict(d)) => d,
            _ => Dict::new(),
        };
        let mut changed = false;
        for f in fonts.iter().chain(&["Helv"]) {
            if font.get(f).is_none() {
                if let Some(fd) = std_font_dict(f) {
                    let fid = self.add(Obj::Dict(fd));
                    font.set(f, Obj::reference(fid));
                    changed = true;
                }
            }
        }
        if changed || af.get("DR").is_none() {
            dr.set("Font", Obj::Dict(font));
            af.set("DR", Obj::Dict(dr));
        }
        self.put(id, Obj::Dict(af));
        Ok(id)
    }

    /// The field node with fully qualified name `name` (terminal or not).
    fn find_node(&self, name: &str) -> Option<Id> {
        let (_, _, af) = self.acro_form()?;
        let Some(Obj::Array(mut level)) = self.val(&af, "Fields") else { return None };
        let mut found = None;
        for seg in name.split('.') {
            found = None;
            for k in &level {
                let Some(id) = k.as_ref_id() else { continue };
                let Some(d) = self.get_dict(id) else { continue };
                if obj_str(self.val(&d, "T").as_ref()).as_deref() == Some(seg) {
                    found = Some(id);
                    level = match self.val(&d, "Kids") {
                        Some(Obj::Array(a)) => a,
                        _ => Vec::new(),
                    };
                    break;
                }
            }
            found?;
        }
        found
    }

    /// Add `child` under `parent` (or to `/Fields`).
    fn link_node(&mut self, af: Id, parent: Option<Id>, child: Id) {
        match parent {
            Some(p) => {
                let mut d = self.get_dict(p).unwrap_or_default();
                let mut kids = match self.val(&d, "Kids") {
                    Some(Obj::Array(a)) => a,
                    _ => Vec::new(),
                };
                kids.push(Obj::reference(child));
                d.set("Kids", Obj::Array(kids));
                self.put(p, Obj::Dict(d));
            }
            None => {
                let mut d = self.get_dict(af).unwrap_or_default();
                let mut fields = match self.val(&d, "Fields") {
                    Some(Obj::Array(a)) => a,
                    _ => Vec::new(),
                };
                fields.push(Obj::reference(child));
                d.set("Fields", Obj::Array(fields));
                self.put(af, Obj::Dict(d));
            }
        }
    }

    /// The parent node for `name` (made when missing): `(parent, partial
    /// name)`.
    fn parent_for(&mut self, af: Id, name: &str) -> Result<(Option<Id>, String), String> {
        let parts: Vec<&str> = name.split('.').collect();
        if parts.iter().any(|p| p.is_empty()) {
            return Err(format!("\"{name}\" is not a valid field name"));
        }
        let mut parent = None;
        for i in 0..parts.len() - 1 {
            let full = parts[..=i].join(".");
            parent = Some(match self.find_node(&full) {
                Some(id) => id,
                None => {
                    let mut d = Dict::new().with("T", Obj::text(parts[i])).with("Kids", Obj::Array(Vec::new()));
                    if let Some(p) = parent {
                        d.set("Parent", Obj::reference(p));
                    }
                    let id = self.add(Obj::Dict(d));
                    self.link_node(af, parent, id);
                    id
                }
            });
        }
        Ok((parent, parts[parts.len() - 1].to_owned()))
    }

    /// The appearance pair of a check box or radio button.
    fn button_states(&mut self, spec: &NewField, on: &str, radio: bool) -> Dict {
        let (w, h) = (spec.rect[2] - spec.rect[0], spec.rect[3] - spec.rect[1]);
        let mut frame = String::from("q\n");
        let shape = |c: &mut String, inset: f64| {
            if radio {
                let r = Rect::new(inset, inset, w - inset, h - inset);
                crate::appear::ellipse_path(c, r);
            } else {
                for v in [inset, inset, w - 2.0 * inset, h - 2.0 * inset] {
                    num(c, v);
                    c.push(' ');
                }
                c.push_str("re\n");
            }
        };
        if let Some(bg) = spec.background {
            frame.push_str(&rgb(bg, false));
            shape(&mut frame, 0.0);
            frame.push_str("f\n");
        }
        if let Some(bc) = spec.border_color {
            frame.push_str(&rgb(bc, true));
            num(&mut frame, spec.border_width);
            frame.push_str(" w\n");
            shape(&mut frame, spec.border_width * 0.5);
            frame.push_str("S\n");
        }
        frame.push_str("Q\n");
        let mut on_c = frame.clone();
        on_c.push_str("q\n");
        on_c.push_str(&rgb(spec.text_color, false));
        let s = w.min(h);
        if radio {
            let d = s * 0.25;
            crate::appear::ellipse_path(&mut on_c, Rect::new(w * 0.5 - d, h * 0.5 - d, w * 0.5 + d, h * 0.5 + d));
            on_c.push_str("f\n");
        } else {
            // ZapfDingbats "4": a check mark.
            let size = if spec.font_size > 0.0 { spec.font_size } else { s * 0.8 };
            on_c.push_str("BT /ZaDb ");
            num(&mut on_c, size);
            on_c.push_str(" Tf ");
            num(&mut on_c, (w - size * 0.846) * 0.5);
            on_c.push(' ');
            num(&mut on_c, (h - size * 0.7) * 0.5);
            on_c.push_str(" Td (4) Tj ET\n");
        }
        on_c.push_str("Q\n");
        let zadb = Dict::new().with(
            "Font",
            Obj::Dict(Dict::new().with("ZaDb", Obj::Dict(std_font_dict("ZaDb").unwrap_or_default()))),
        );
        let bbox = Rect::new(0.0, 0.0, w, h);
        let on_id = self.add(crate::annot::form_xobject(bbox, None, zadb, on_c));
        let off_id = self.add(crate::annot::form_xobject(bbox, None, Dict::new(), frame));
        Dict::new().with(on, Obj::reference(on_id)).with("Off", Obj::reference(off_id))
    }

    /// Make a field with its widget on `spec.page` (or, for a radio button
    /// whose group exists, add the button to the group). Returns the
    /// field's index in [`EditSession::forms`].
    pub fn add_field(&mut self, spec: &NewField) -> Result<usize, String> {
        let p = self.permissions();
        if !(p.modify || p.owner) {
            return Err("the document's permissions do not allow adding form fields".into());
        }
        let geo = *self.page_count_check(spec.page)?;
        let r = spec.rect;
        if !(r[2] > r[0] && r[3] > r[1]) {
            return Err("the field's rectangle is empty".into());
        }
        let font = if std_font_dict(&spec.font).is_some() && spec.font != "ZaDb" { spec.font.clone() } else { "Helv".into() };
        let af = self.ensure_acro_form(&[font.as_str(), "ZaDb"])?;
        let existing = self.find_node(&spec.name);
        let is_radio = matches!(spec.kind, NewFieldKind::Radio { .. });
        if existing.is_some() && !is_radio {
            return Err(format!("there is a field \"{}\" already", spec.name));
        }
        let mut da = format!("/{font} ");
        num(&mut da, spec.font_size.max(0.0));
        da.push_str(" Tf ");
        da.push_str(&rgb(spec.text_color, false).replace('\n', ""));
        let mut w = Dict::new()
            .with("Type", Obj::name("Annot"))
            .with("Subtype", Obj::name("Widget"))
            .with("Rect", Obj::nums(&r))
            .with("P", Obj::reference(geo.id))
            .with("F", Obj::Int(4 | if spec.hidden { 2 } else { 0 }));
        let mut mk = Dict::new();
        if let Some(bc) = spec.border_color {
            mk.set("BC", color(bc));
            w.set("BS", Obj::Dict(Dict::new().with("W", Obj::num(spec.border_width)).with("S", Obj::name("S"))));
        }
        if let Some(bg) = spec.background {
            mk.set("BG", color(bg));
        }
        let mut field = Dict::new();
        let mut ff = spec.flags;
        let (parent, partial) = if is_radio && existing.is_some() { (existing, String::new()) } else { self.parent_for(af, &spec.name)? };
        match &spec.kind {
            NewFieldKind::Text { multiline, password, comb, max_len, file_select } => {
                field.set("FT", Obj::name("Tx"));
                ff |= if *multiline { flags::MULTILINE } else { 0 }
                    | if *password { flags::PASSWORD } else { 0 }
                    | if *comb { flags::COMB } else { 0 }
                    | if *file_select { flags::FILE_SELECT } else { 0 };
                if let Some(m) = max_len {
                    field.set("MaxLen", Obj::Int(*m as i64));
                }
            }
            NewFieldKind::CheckBox { export } => {
                field.set("FT", Obj::name("Btn"));
                mk.set("CA", Obj::text("4"));
                let states = self.button_states(spec, export, false);
                let on = spec.value.as_deref() == Some(export.as_str());
                w.set("AP", Obj::Dict(Dict::new().with("N", Obj::Dict(states))));
                w.set("AS", Obj::name(if on { export } else { "Off" }));
                field.set("V", Obj::name(if on { export } else { "Off" }));
                if spec.default_value.as_deref() == Some(export.as_str()) {
                    field.set("DV", Obj::name(export));
                }
            }
            NewFieldKind::Radio { export } => {
                mk.set("CA", Obj::text("l"));
                let states = self.button_states(spec, export, true);
                w.set("AP", Obj::Dict(Dict::new().with("N", Obj::Dict(states))));
                let on = spec.value.as_deref() == Some(export.as_str());
                w.set("AS", Obj::name(if on { export } else { "Off" }));
            }
            NewFieldKind::Combo { options, editable } => {
                field.set("FT", Obj::name("Ch"));
                ff |= flags::COMBO | if *editable { flags::EDIT } else { 0 };
                field.set("Opt", opt_array(options));
            }
            NewFieldKind::List { options, multi_select } => {
                field.set("FT", Obj::name("Ch"));
                ff |= if *multi_select { flags::MULTI_SELECT } else { 0 };
                field.set("Opt", opt_array(options));
            }
            NewFieldKind::PushButton { caption } => {
                field.set("FT", Obj::name("Btn"));
                ff |= flags::PUSHBUTTON;
                mk.set("CA", Obj::text(caption));
                if spec.background.is_none() {
                    mk.set("BG", color([0.75, 0.75, 0.75]));
                }
            }
            NewFieldKind::Signature => {
                field.set("FT", Obj::name("Sig"));
            }
        }
        if !mk.0.is_empty() {
            w.set("MK", Obj::Dict(mk));
        }
        w.set("DA", Obj::text(&da));
        if spec.align > 0 {
            w.set("Q", Obj::Int(spec.align.min(2) as i64));
        }
        let text_like = matches!(spec.kind, NewFieldKind::Text { .. } | NewFieldKind::Combo { .. } | NewFieldKind::List { .. });
        if text_like {
            if let Some(v) = &spec.value {
                field.set("V", Obj::text(&crate::font::nfc(v)));
            }
            if let Some(v) = &spec.default_value {
                field.set("DV", Obj::text(v));
            }
        }
        // The widget: merged with the field, or a kid of the radio group.
        let widget_id = if is_radio {
            let group = match existing {
                Some(g) => g,
                None => {
                    let mut g = Dict::new()
                        .with("FT", Obj::name("Btn"))
                        .with("Ff", Obj::Int((flags::RADIO | flags::NO_TOGGLE_TO_OFF | ff) as i64))
                        .with("T", Obj::text(&partial))
                        .with("Kids", Obj::Array(Vec::new()));
                    if let Some(t) = &spec.tooltip {
                        g.set("TU", Obj::text(t));
                    }
                    let on = match &spec.kind {
                        NewFieldKind::Radio { export } if spec.value.as_deref() == Some(export.as_str()) => export.clone(),
                        _ => "Off".into(),
                    };
                    g.set("V", Obj::name(&on));
                    if let Some(dv) = &spec.default_value {
                        g.set("DV", Obj::name(dv));
                    }
                    if let Some(p) = parent {
                        g.set("Parent", Obj::reference(p));
                    }
                    let gid = self.add(Obj::Dict(g));
                    self.link_node(af, parent, gid);
                    gid
                }
            };
            w.set("Parent", Obj::reference(group));
            let wid = self.add(Obj::Dict(w));
            self.link_node(af, Some(group), wid);
            if let NewFieldKind::Radio { export } = &spec.kind {
                if spec.value.as_deref() == Some(export.as_str()) {
                    let mut g = self.get_dict(group).unwrap_or_default();
                    g.set("V", Obj::name(export));
                    self.put(group, Obj::Dict(g));
                }
            }
            wid
        } else {
            for (k, v) in field.0 {
                w.0.push((k, v));
            }
            w.set("T", Obj::text(&partial));
            if ff != 0 {
                w.set("Ff", Obj::Int(ff as i64));
            }
            if let Some(t) = &spec.tooltip {
                w.set("TU", Obj::text(t));
            }
            if let Some(p) = parent {
                w.set("Parent", Obj::reference(p));
            }
            let wid = self.add(Obj::Dict(w));
            self.link_node(af, parent, wid);
            wid
        };
        if matches!(spec.kind, NewFieldKind::Signature) {
            let mut d = self.get_dict(af).unwrap_or_default();
            let fl = self.val_num(&d, "SigFlags").unwrap_or(0.0) as i64;
            d.set("SigFlags", Obj::Int(fl | 1));
            self.put(af, Obj::Dict(d));
        }
        let mut annots = self.page_annots(spec.page);
        annots.push(Obj::reference(widget_id));
        self.set_page_annots(spec.page, annots);
        self.reload_forms();
        let fi = self.field_by_name(&spec.name).ok_or("the new field cannot be found")?;
        self.design_appearance(fi, widget_id)?;
        Ok(fi)
    }

    /// The appearance of a widget made or changed by the designer.
    fn design_appearance(&mut self, fi: usize, widget: Id) -> Result<(), String> {
        let f = self.forms().fields[fi].clone();
        let Some(w) = f.widgets.iter().find(|w| w.id == widget).cloned() else { return Ok(()) };
        match f.kind {
            FieldKind::Text | FieldKind::Combo | FieldKind::List => self.regenerate(&f, &w)?,
            FieldKind::PushButton => self.make_push_appearance(f.da.as_deref(), &w)?,
            FieldKind::Signature => {
                let (bw, bh) = (w.rect[2] - w.rect[0], w.rect[3] - w.rect[1]);
                let mut c = String::from("q 0.5 G 1 w 0.5 0.5 ");
                num(&mut c, (bw - 1.0).max(0.0));
                c.push(' ');
                num(&mut c, (bh - 1.0).max(0.0));
                c.push_str(" re S Q\n");
                let x = self.add(crate::annot::form_xobject(Rect::new(0.0, 0.0, bw, bh), None, Dict::new(), c));
                let mut d = self.get_dict(w.id).unwrap_or_default();
                d.set("AP", Obj::Dict(Dict::new().with("N", Obj::reference(x))));
                self.put(w.id, Obj::Dict(d));
            }
            FieldKind::CheckBox | FieldKind::Radio => {}
        }
        if let Some(p) = w.page {
            self.touch(p);
        }
        self.reload_forms();
        Ok(())
    }

    /// Give `field` the partial name `partial` (its last name part).
    pub fn rename_field(&mut self, field: usize, partial: &str) -> Result<(), String> {
        if partial.is_empty() || partial.contains('.') {
            return Err(format!("\"{partial}\" is not a valid field name"));
        }
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        let new_name = match f.name.rsplit_once('.') {
            Some((parent, _)) => format!("{parent}.{partial}"),
            None => partial.to_owned(),
        };
        if new_name == f.name {
            return Ok(());
        }
        if self.find_node(&new_name).is_some() {
            return Err(format!("there is a field \"{new_name}\" already"));
        }
        let mut d = self.get_dict(f.id).ok_or("the field is missing")?;
        d.set("T", Obj::text(partial));
        self.put(f.id, Obj::Dict(d));
        self.reload_forms();
        Ok(())
    }

    /// Move or resize a widget (`rect` in user space); its appearance is
    /// made again for text and choice fields (others are scaled).
    pub fn set_widget_rect(&mut self, field: usize, widget: usize, rect: [f64; 4]) -> Result<(), String> {
        if !(rect[2] > rect[0] && rect[3] > rect[1]) {
            return Err("the rectangle is empty".into());
        }
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        let w = f.widgets.get(widget).ok_or("no such widget")?.clone();
        let mut d = self.get_dict(w.id).ok_or("the widget is missing")?;
        d.set("Rect", Obj::nums(&rect));
        self.put(w.id, Obj::Dict(d));
        if let Some(p) = w.page {
            self.touch(p);
        }
        self.reload_forms();
        if matches!(f.kind, FieldKind::Text | FieldKind::Combo | FieldKind::List | FieldKind::PushButton) {
            self.design_appearance(field, w.id)?;
        }
        Ok(())
    }

    /// Delete a field with all its widgets.
    pub fn delete_field(&mut self, field: usize) -> Result<(), String> {
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        let ids: Vec<Id> = f.widgets.iter().map(|w| w.id).collect();
        for page in 0..self.pages.len() {
            let annots = self.page_annots(page);
            let kept: Vec<Obj> = annots.iter().filter(|a| !a.as_ref_id().is_some_and(|i| ids.contains(&i))).cloned().collect();
            if kept.len() != annots.len() {
                self.set_page_annots(page, kept);
            }
        }
        self.prune_fields(&ids);
        for id in &ids {
            if self.is_new(*id) {
                self.drop_new_tree(*id, None);
            }
        }
        self.reload_forms();
        Ok(())
    }

    /// Set the tab order of `page`: its widgets in `order` (field, widget),
    /// the others after them as they were. `/Annots` is reordered and
    /// `/Tabs` removed (the order of `/Annots` then applies).
    pub fn set_tab_order(&mut self, page: usize, order: &[(usize, usize)]) -> Result<(), String> {
        let geo = *self.page_count_check(page)?;
        let forms = self.forms();
        let mut ids: Vec<Id> = Vec::new();
        for &(f, w) in order {
            let id = forms.fields.get(f).and_then(|x| x.widgets.get(w)).ok_or("no such widget")?.id;
            ids.push(id);
        }
        let annots = self.page_annots(page);
        let widgets_now: Vec<Obj> = annots.iter().filter(|a| a.as_ref_id().is_some_and(|i| ids.contains(&i))).cloned().collect();
        if widgets_now.len() != ids.len() {
            return Err("a widget is not on this page".into());
        }
        let mut sorted = ids.iter().map(|&i| Obj::reference(i));
        let new: Vec<Obj> = annots
            .iter()
            .map(|a| if a.as_ref_id().is_some_and(|i| ids.contains(&i)) { sorted.next().unwrap_or(a.clone()) } else { a.clone() })
            .collect();
        self.set_page_annots(page, new);
        if let Some(mut d) = self.get_dict(geo.id) {
            if d.remove("Tabs").is_some() {
                self.put(geo.id, Obj::Dict(d));
            }
        }
        self.reload_forms();
        Ok(())
    }

    /// Put copies of widget `widget` of `field` on `pages` (same place,
    /// same appearance; the same field, so they show the same value). A
    /// field merged with its widget is split into a field and kids first.
    pub fn duplicate_widget(&mut self, field: usize, widget: usize, pages: &[usize]) -> Result<usize, String> {
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        let w = f.widgets.get(widget).ok_or("no such widget")?.clone();
        for &p in pages {
            self.page_count_check(p)?;
        }
        let mut parent = f.id;
        if f.id == w.id {
            // Split: the field's entries go to a new parent object.
            let mut wd = self.get_dict(w.id).ok_or("the widget is missing")?;
            let mut fd = Dict::new();
            for k in FIELD_KEYS {
                if let Some(v) = wd.remove(k) {
                    fd.set(k, v);
                }
            }
            for k in ["DA", "Q", "AA", "Parent"] {
                if let Some(v) = wd.get(k).cloned() {
                    fd.set(k, v);
                }
            }
            let up = fd.get("Parent").and_then(Obj::as_ref_id);
            fd.set("Kids", Obj::Array(vec![Obj::reference(w.id)]));
            let new_parent = self.add(Obj::Dict(fd));
            wd.set("Parent", Obj::reference(new_parent));
            self.put(w.id, Obj::Dict(wd));
            // The new parent takes the old object's place in the tree.
            match up {
                Some(u) => {
                    let mut ud = self.get_dict(u).unwrap_or_default();
                    if let Some(Obj::Array(k)) = self.val(&ud, "Kids") {
                        ud.set("Kids", Obj::Array(k.into_iter().map(|x| if x.as_ref_id() == Some(w.id) { Obj::reference(new_parent) } else { x }).collect()));
                    }
                    self.put(u, Obj::Dict(ud));
                }
                None => {
                    let (af_id, indirect, mut af) = self.acro_form().ok_or("the form is missing")?;
                    if let Some(Obj::Array(fl)) = self.val(&af, "Fields") {
                        af.set("Fields", Obj::Array(fl.into_iter().map(|x| if x.as_ref_id() == Some(w.id) { Obj::reference(new_parent) } else { x }).collect()));
                    }
                    if indirect {
                        self.put(af_id, Obj::Dict(af));
                    } else if let Some(mut c) = self.get_dict(af_id) {
                        c.set("AcroForm", Obj::Dict(af));
                        self.put(af_id, Obj::Dict(c));
                    }
                }
            }
            parent = new_parent;
        }
        let template = self.get_dict(w.id).ok_or("the widget is missing")?;
        let mut n = 0;
        for &p in pages {
            if Some(p) == w.page {
                continue;
            }
            let mut d = template.clone();
            d.set("P", Obj::reference(self.pages[p].id));
            d.set("Parent", Obj::reference(parent));
            d.remove("StructParent");
            let id = self.add(Obj::Dict(d));
            let mut pd = self.get_dict(parent).unwrap_or_default();
            let mut kids = match self.val(&pd, "Kids") {
                Some(Obj::Array(a)) => a,
                _ => Vec::new(),
            };
            kids.push(Obj::reference(id));
            pd.set("Kids", Obj::Array(kids));
            self.put(parent, Obj::Dict(pd));
            let mut annots = self.page_annots(p);
            annots.push(Obj::reference(id));
            self.set_page_annots(p, annots);
            n += 1;
        }
        self.reload_forms();
        Ok(n)
    }

    /// Change the properties of an existing field in place (see
    /// [`FieldEdit`]): the field's dictionary and its widgets' are updated
    /// and the appearances made again. Everything else is kept as it is:
    /// the objects (so widget identifiers and the pages' `/Annots` order,
    /// i.e. the tab order), scripts (`/AA`), actions (`/A`), the `/Kids`
    /// structure, values. For every widget of the field (radio groups,
    /// duplicated widgets). A signed signature field is not changed.
    pub fn edit_field(&mut self, field: usize, edit: &FieldEdit) -> Result<(), String> {
        let p = self.permissions();
        if !(p.modify || p.owner) {
            return Err("the document's permissions do not allow changing form fields".into());
        }
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        if f.signed {
            return Err("a signed signature field cannot be changed".into());
        }
        let text = f.kind == FieldKind::Text;
        let choice = matches!(f.kind, FieldKind::Combo | FieldKind::List);
        let button = matches!(f.kind, FieldKind::CheckBox | FieldKind::Radio);
        if (edit.multiline.is_some() || edit.password.is_some() || edit.max_len.is_some()) && !text {
            return Err("only text fields are multi-line, password or limited in length".into());
        }
        if edit.options.is_some() && !choice {
            return Err("only combo and list boxes have options".into());
        }
        if edit.export_values.is_some() && !button {
            return Err("only check boxes and radio buttons have export values".into());
        }
        if edit.caption.is_some() && f.kind != FieldKind::PushButton {
            return Err("only push buttons have a caption".into());
        }
        if let Some(Some(n)) = edit.export_values.as_ref().map(|v| v.iter().find(|e| e.is_empty() || e.as_str() == "Off")) {
            return Err(format!("\"{n}\" cannot be an export value"));
        }
        // The default appearance (font, size, colour).
        let old_da = parse_da(f.da.as_deref().unwrap_or("/Helv 0 Tf 0 g"));
        let font = match &edit.font {
            Some(name) if std_font_dict(name).is_some() && name != "ZaDb" => {
                self.ensure_acro_form(&[name.as_str()])?;
                Some(name.clone())
            }
            Some(name) => {
                let in_dr = self.acro_form().is_some_and(|(_, _, af)| {
                    matches!(self.val(&af, "DR"), Some(Obj::Dict(dr)) if matches!(self.val(&dr, "Font"), Some(Obj::Dict(fd)) if fd.get(name).is_some()))
                });
                if !in_dr {
                    return Err(format!("the form has no font \"{name}\""));
                }
                Some(name.clone())
            }
            None => None,
        };
        let new_da = (font.is_some() || edit.font_size.is_some() || edit.text_color.is_some()).then(|| {
            let mut da = String::from("/");
            da.push_str(&font.clone().unwrap_or_else(|| String::from_utf8_lossy(&old_da.font).into_owned()));
            da.push(' ');
            num(&mut da, edit.font_size.unwrap_or(old_da.size).max(0.0));
            da.push_str(" Tf ");
            match edit.text_color {
                Some(c) => da.push_str(rgb(c, false).trim_end()),
                None => da.push_str(&old_da.color),
            }
            da
        });

        // The field's own entries.
        let mut fd = self.get_dict(f.id).ok_or("the field is missing")?;
        match &edit.tooltip {
            Some(Some(t)) => fd.set("TU", Obj::text(t)),
            Some(None) => {
                fd.remove("TU");
            }
            None => {}
        }
        let mut ff = f.flags;
        let mut bit = |on: Option<bool>, b: u32| match on {
            Some(true) => ff |= b,
            Some(false) => ff &= !b,
            None => {}
        };
        bit(edit.required, flags::REQUIRED);
        bit(edit.read_only, flags::READ_ONLY);
        bit(edit.multiline, flags::MULTILINE);
        bit(edit.password, flags::PASSWORD);
        if ff != f.flags {
            fd.set("Ff", Obj::Int(ff as i64));
        }
        if let Some(m) = edit.max_len {
            match m {
                Some(n) => {
                    fd.set("MaxLen", Obj::Int(n as i64));
                    if f.value.chars().count() > n {
                        fd.set("V", Obj::text(&f.value.chars().take(n).collect::<String>()));
                    }
                }
                None => {
                    fd.remove("MaxLen");
                }
            }
        }
        if let Some(opts) = &edit.options {
            fd.set("Opt", opt_array(opts));
            if f.kind == FieldKind::List {
                let mut idx: Vec<i64> = f.values.iter().filter_map(|v| opts.iter().position(|(e, _)| e == v)).map(|i| i as i64).collect();
                idx.sort_unstable();
                if idx.is_empty() {
                    fd.remove("I");
                } else {
                    fd.set("I", Obj::Array(idx.into_iter().map(Obj::Int).collect()));
                }
            }
        }
        match (&edit.default_value, button) {
            (Some(Some(v)), true) => fd.set("DV", Obj::name(v)),
            (Some(Some(v)), false) => fd.set("DV", Obj::text(v)),
            (Some(None), _) => {
                fd.remove("DV");
            }
            (None, _) => {}
        }
        if let Some(da) = &new_da {
            fd.set("DA", Obj::text(da));
        }
        if let Some(q) = edit.align {
            fd.set("Q", Obj::Int(q.min(2) as i64));
        }
        // Export values: through `/Opt` when the field has one, else the
        // widgets' "on" state names (with the value).
        let mut renames: Vec<(usize, Vec<u8>, String)> = Vec::new();
        if let Some(ev) = &edit.export_values {
            let has_opt = matches!(self.val(&fd, "Opt"), Some(Obj::Array(_)));
            if has_opt {
                let Some(Obj::Array(mut opt)) = self.val(&fd, "Opt") else { unreachable!() };
                for (i, e) in ev.iter().enumerate().take(f.widgets.len()) {
                    if i < opt.len() {
                        opt[i] = Obj::text(e);
                    }
                }
                fd.set("Opt", Obj::Array(opt));
            } else {
                for (i, e) in ev.iter().enumerate().take(f.widgets.len()) {
                    if let Some(on) = &f.widgets[i].on_state {
                        if on.as_slice() != e.as_bytes() {
                            renames.push((i, on.clone(), e.clone()));
                        }
                    }
                }
                let rename = |o: &Obj| -> Option<Obj> {
                    let Obj::Name(n) = o else { return None };
                    renames.iter().find(|(_, old, _)| old == n).map(|(_, _, new)| Obj::name(new))
                };
                for k in ["V", "DV"] {
                    if let Some(nv) = fd.get(k).and_then(|v| rename(v)) {
                        fd.set(k, nv);
                    }
                }
            }
        }
        self.put(f.id, Obj::Dict(fd));

        // The widgets' own entries.
        for (wi, w) in f.widgets.iter().enumerate() {
            let mut wd = self.get_dict(w.id).ok_or("a widget is missing")?;
            let mut changed = false;
            if w.id != f.id {
                if let (Some(da), true) = (&new_da, wd.get("DA").is_some()) {
                    wd.set("DA", Obj::text(da));
                    changed = true;
                }
                if let (Some(q), true) = (edit.align, wd.get("Q").is_some()) {
                    wd.set("Q", Obj::Int(q.min(2) as i64));
                    changed = true;
                }
            }
            if edit.border_color.is_some() || edit.background.is_some() || edit.caption.is_some() {
                let mut mk = match self.val(&wd, "MK") {
                    Some(Obj::Dict(m)) => m,
                    _ => Dict::new(),
                };
                match edit.border_color {
                    Some(Some(c)) => mk.set("BC", color(c)),
                    Some(None) => {
                        mk.remove("BC");
                    }
                    None => {}
                }
                match edit.background {
                    Some(Some(c)) => mk.set("BG", color(c)),
                    Some(None) => {
                        mk.remove("BG");
                    }
                    None => {}
                }
                if let Some(c) = &edit.caption {
                    mk.set("CA", Obj::text(c));
                }
                wd.set("MK", Obj::Dict(mk));
                changed = true;
            }
            if let Some(bw) = edit.border_width {
                let mut bs = match self.val(&wd, "BS") {
                    Some(Obj::Dict(b)) => b,
                    _ => Dict::new().with("S", Obj::name("S")),
                };
                bs.set("W", Obj::num(bw.max(0.0)));
                wd.set("BS", Obj::Dict(bs));
                changed = true;
            }
            // Renamed "on" state: the appearance states and `/AS`.
            if let Some((_, old, new)) = renames.iter().find(|(i, _, _)| *i == wi) {
                if let Some(Obj::Dict(mut ap)) = self.val(&wd, "AP") {
                    for k in ["N", "D"] {
                        if let Some(Obj::Dict(mut states)) = self.val(&ap, k) {
                            for e in states.0.iter_mut() {
                                if &e.0 == old {
                                    e.0 = new.as_bytes().to_vec();
                                }
                            }
                            ap.set(k, Obj::Dict(states));
                        }
                    }
                    wd.set("AP", Obj::Dict(ap));
                }
                if wd.name("AS") == Some(old.as_slice()) {
                    wd.set("AS", Obj::name(new));
                }
                if w.id != f.id {
                    for k in ["V", "DV"] {
                        if matches!(wd.get(k), Some(Obj::Name(n)) if n == old) {
                            wd.set(k, Obj::name(new));
                        }
                    }
                }
                changed = true;
            }
            if changed {
                self.put(w.id, Obj::Dict(wd));
            }
            if let Some(p) = w.page {
                self.touch(p);
            }
        }
        self.reload_forms();

        // The appearances, with the new properties.
        let f2 = self.forms().fields[field].clone();
        match f2.kind {
            FieldKind::CheckBox | FieldKind::Radio if edit.changes_button_look() => {
                let da = parse_da(f2.da.as_deref().unwrap_or("/Helv 0 Tf 0 g"));
                for (wi, w) in f2.widgets.iter().enumerate() {
                    let Some(on) = w.on_state.clone() else { continue };
                    let look = self.widget_look(field, wi).ok_or("a widget is missing")?;
                    let mut spec = NewField::new(&f2.name, NewFieldKind::CheckBox { export: String::new() }, 0, w.rect);
                    spec.rect = [0.0, 0.0, w.rect[2] - w.rect[0], w.rect[3] - w.rect[1]];
                    spec.border_color = look.border_color;
                    spec.background = look.background;
                    spec.border_width = look.border_width;
                    spec.text_color = da_rgb(&da.color);
                    spec.font_size = da.size;
                    let on = String::from_utf8_lossy(&on).into_owned();
                    let states = self.button_states(&spec, &on, f2.kind == FieldKind::Radio);
                    let mut wd = self.get_dict(w.id).ok_or("a widget is missing")?;
                    let mut ap = match self.val(&wd, "AP") {
                        Some(Obj::Dict(a)) => a,
                        _ => Dict::new(),
                    };
                    ap.set("N", Obj::Dict(states));
                    // The down appearance would show the old look.
                    ap.remove("D");
                    wd.set("AP", Obj::Dict(ap));
                    self.put(w.id, Obj::Dict(wd));
                }
                self.reload_forms();
            }
            FieldKind::CheckBox | FieldKind::Radio => {}
            _ => {
                for w in &f2.widgets {
                    self.design_appearance(field, w.id)?;
                }
            }
        }
        Ok(())
    }
}

fn opt_array(options: &[(String, String)]) -> Obj {
    Obj::Array(
        options
            .iter()
            .map(|(e, d)| if e == d { Obj::text(e) } else { Obj::Array(vec![Obj::text(e), Obj::text(d)]) })
            .collect(),
    )
}

fn rgb(c: [f32; 3], stroke: bool) -> String {
    let mut s = String::new();
    for v in c {
        num(&mut s, (v as f64 * 1000.0).round() / 1000.0);
        s.push(' ');
    }
    s.push_str(if stroke { "RG\n" } else { "rg\n" });
    s
}
