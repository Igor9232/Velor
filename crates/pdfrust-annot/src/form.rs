//! Interactive forms (AcroForm): text fields, check boxes, radio buttons,
//! combo and list boxes. The field tree is read the first time it is
//! needed (every entry may be an indirect object). Changing a value writes
//! `/V` on the field (and drops a stale rich-text value, `/RV`),
//! regenerates the widgets' normal appearances (text and choice fields:
//! the field's `/DA` font, size and colour, `/Q` alignment, comb and
//! multi-line layout; the font as `font.rs` chooses it) or sets their
//! `/AS` state (buttons). JavaScript (`/AA`, calculations, validation,
//! formatting) is never run; push buttons and signatures are left alone.

use std::collections::{HashMap, HashSet};

use pdfrust_core::kurbo::{Point, Rect};

use crate::annot::form_xobject;
use crate::font::{glyph_char, nfc, visual_order, win_ansi, Encoder, ExistingFont, StdFont};
use crate::obj::{decode_text, Dict, Id, Obj};
use crate::session::EditSession;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    CheckBox,
    Radio,
    PushButton,
    Combo,
    List,
    Signature,
}

/// Field flags (`/Ff`), PDF 32000 12.7.4.
pub mod flags {
    pub const READ_ONLY: u32 = 1;
    pub const REQUIRED: u32 = 1 << 1;
    pub const NO_EXPORT: u32 = 1 << 2;
    pub const MULTILINE: u32 = 1 << 12;
    pub const PASSWORD: u32 = 1 << 13;
    pub const NO_TOGGLE_TO_OFF: u32 = 1 << 14;
    pub const RADIO: u32 = 1 << 15;
    pub const PUSHBUTTON: u32 = 1 << 16;
    pub const COMBO: u32 = 1 << 17;
    /// Combo boxes: the user may type a value of their own.
    pub const EDIT: u32 = 1 << 18;
    pub const SORT: u32 = 1 << 19;
    pub const FILE_SELECT: u32 = 1 << 20;
    /// List boxes: more than one option may be selected.
    pub const MULTI_SELECT: u32 = 1 << 21;
    pub const DO_NOT_SPELL_CHECK: u32 = 1 << 22;
    pub const DO_NOT_SCROLL: u32 = 1 << 23;
    pub const COMB: u32 = 1 << 24;
    /// Radio buttons with the same "on" state turn on and off together.
    pub const RADIOS_IN_UNISON: u32 = 1 << 25;
    pub const RICH_TEXT: u32 = 1 << 25;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Widget {
    pub id: Id,
    pub page: Option<usize>,
    /// `/Rect` in user space.
    pub rect: [f64; 4],
    /// Check boxes and radio buttons: the name of the "on" appearance.
    pub on_state: Option<Vec<u8>>,
    /// Current appearance state (`/AS`).
    pub state: Option<Vec<u8>>,
    pub hidden: bool,
    /// It has a normal appearance (`/AP /N`).
    pub has_appearance: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub id: Id,
    /// Fully qualified name.
    pub name: String,
    pub kind: FieldKind,
    pub flags: u32,
    /// Text and choice fields: the value (of a multiple selection, the
    /// first); buttons: the state name of the value (`Off` when nothing is
    /// on).
    pub value: String,
    /// Choice fields: every selected value (more than one in a list box
    /// with `MultiSelect`).
    pub values: Vec<String>,
    pub da: Option<String>,
    /// Alignment (`/Q`): 0 left, 1 centre, 2 right.
    pub quadding: u8,
    /// Choice fields: (export value, displayed text). Check boxes and radio
    /// buttons with `/Opt`: (state name, export value), one per widget.
    pub options: Vec<(String, String)>,
    pub max_len: Option<usize>,
    /// List boxes: the first option shown (`/TI`).
    pub top_index: usize,
    /// Signature fields: signed (`/V` is a signature).
    pub signed: bool,
    pub widgets: Vec<Widget>,
    /// The tooltip / alternate name (`/TU`).
    pub tooltip: Option<String>,
    /// The default value (`/DV`, inheritable): what a reset sets.
    pub default_values: Vec<String>,
}

impl Field {
    pub fn read_only(&self) -> bool {
        self.flags & flags::READ_ONLY != 0
    }

    pub fn multiline(&self) -> bool {
        self.kind == FieldKind::Text && self.flags & flags::MULTILINE != 0
    }

    pub fn password(&self) -> bool {
        self.kind == FieldKind::Text && self.flags & flags::PASSWORD != 0
    }

    /// A text field in `MaxLen` equal cells.
    pub fn comb(&self) -> bool {
        self.kind == FieldKind::Text
            && self.flags & flags::COMB != 0
            && self.flags & (flags::MULTILINE | flags::PASSWORD | flags::FILE_SELECT) == 0
            && self.max_len.is_some_and(|n| n > 0)
    }

    /// A combo box the user may type a value of their own into.
    pub fn editable_combo(&self) -> bool {
        self.kind == FieldKind::Combo && self.flags & flags::EDIT != 0
    }

    /// A list box where more than one option may be selected.
    pub fn multi_select(&self) -> bool {
        self.kind == FieldKind::List && self.flags & flags::MULTI_SELECT != 0
    }

    /// Whether the user can change it here.
    pub fn editable(&self) -> bool {
        !self.read_only()
            && matches!(self.kind, FieldKind::Text | FieldKind::CheckBox | FieldKind::Radio | FieldKind::Combo | FieldKind::List)
    }

    /// The text shown for a choice value.
    pub fn display_of(&self, value: &str) -> String {
        self.options.iter().find(|(e, _)| e == value).map_or_else(|| value.to_owned(), |(_, d)| d.clone())
    }

    /// Check boxes and radio buttons: the export value of widget `w` (its
    /// `/Opt` entry, else its "on" state name).
    pub fn export_value(&self, w: usize) -> Option<String> {
        let widget = self.widgets.get(w)?;
        let on = widget.on_state.as_ref().map(|s| String::from_utf8_lossy(s).into_owned());
        if let Some((_, e)) = self.options.get(w) {
            return Some(e.clone());
        }
        on
    }

    /// Whether widget `w` (a check box or radio button) is on.
    pub fn is_on(&self, w: usize) -> bool {
        let Some(widget) = self.widgets.get(w) else { return false };
        match (&widget.on_state, &widget.state) {
            (Some(on), Some(st)) => on == st,
            (Some(on), None) => on == self.value.as_bytes(),
            _ => false,
        }
    }
}

/// How a widget looks (see [`EditSession::widget_look`]).
#[derive(Debug, Clone, PartialEq)]
pub struct WidgetLook {
    pub border_color: Option<[f32; 3]>,
    pub background: Option<[f32; 3]>,
    pub border_width: f64,
    /// A push button's caption.
    pub caption: Option<String>,
}

/// An `/MK` colour array as RGB (grey and CMYK converted); `None` when
/// absent or empty (transparent).
pub(crate) fn rgb_of(o: Option<&Obj>) -> Option<[f32; 3]> {
    let Obj::Array(a) = o? else { return None };
    let v: Vec<f32> = a.iter().filter_map(|x| x.as_f64().map(|f| f.clamp(0.0, 1.0) as f32)).collect();
    match v.len() {
        1 => Some([v[0]; 3]),
        3 => Some([v[0], v[1], v[2]]),
        4 => {
            let k = 1.0 - v[3];
            Some([(1.0 - v[0]) * k, (1.0 - v[1]) * k, (1.0 - v[2]) * k])
        }
        _ => None,
    }
}

/// The form of a document.
#[derive(Debug, Default, Clone)]
pub struct Forms {
    pub fields: Vec<Field>,
    /// Per page: (field, widget) of the widgets on it, in `/Annots` order.
    pub by_page: Vec<Vec<(usize, usize)>>,
    /// `/DR /Font` of the form.
    dr_fonts: Dict,
    default_da: Option<String>,
    /// `/NeedAppearances`.
    pub need_appearances: bool,
    /// Session settings of the form features (kept when the field tree is
    /// read again).
    pub(crate) settings: FormSettings,
    /// The fields' scripts as recognized (see `calc.rs`), read on first use.
    pub(crate) scripts: Option<Vec<crate::calc::FieldScripts>>,
}

/// Settings of the form features of a session.
#[derive(Debug, Clone)]
pub(crate) struct FormSettings {
    /// Run the recognized calculations after a value changes.
    pub calculate: bool,
    /// What to do with an XFA form's data when values change.
    pub xfa: crate::xfa::XfaSaveMode,
}

impl Default for FormSettings {
    fn default() -> Self {
        FormSettings { calculate: true, xfa: crate::xfa::XfaSaveMode::Keep }
    }
}

/// The session settings of the form features, to carry over to a session
/// made again (the app rebuilds its session on undo): see
/// [`EditSession::session_settings`], [`EditSession::restore_session_settings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionSettings {
    /// Run the recognized calculations after a value changes.
    pub calculate: bool,
    /// What happens to an XFA form's data.
    pub xfa: crate::xfa::XfaSaveMode,
}

impl Default for SessionSettings {
    fn default() -> Self {
        let f = FormSettings::default();
        SessionSettings { calculate: f.calculate, xfa: f.xfa }
    }
}

impl Forms {
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// The index of the field with the fully qualified name `name`.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|f| f.name == name)
    }
}

/// A page's tab order (`/Tabs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabOrder {
    Rows,
    Columns,
    Structure,
    /// `/A` or `/W` (PDF 2.0): the order of `/Annots`.
    Annotations,
}

/// What a field allows, from its flags (PDF 32000 12.7.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldConstraints {
    pub read_only: bool,
    pub required: bool,
    pub no_export: bool,
    /// Text fields: at most this many characters (longer values are cut).
    pub max_len: Option<usize>,
    pub multiline: bool,
    /// Typed characters are not shown; the value is not written into the
    /// appearance and not exported unless asked.
    pub password: bool,
    /// The value is the name of a file (the editor offers a file picker;
    /// the file is never read here).
    pub file_select: bool,
    pub spell_check: bool,
    /// The text may be longer than the field shows (`DoNotScroll` off).
    pub scroll: bool,
    pub comb: bool,
    pub rich_text: bool,
    /// Choice fields: the value is committed as soon as it is chosen.
    pub commit_on_change: bool,
}

/// What a `/DA` string sets.
#[derive(Debug, Clone, PartialEq)]
pub struct Da {
    pub font: Vec<u8>,
    /// 0: auto.
    pub size: f64,
    /// The colour operator with its operands, e.g. `0 g`.
    pub color: String,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(String),
    Name(Vec<u8>),
    Op(String),
    Other,
}

fn is_delim(b: u8) -> bool {
    b"()<>[]{}/%".contains(&b)
}

/// The tokens of a content stream fragment (names decoded, strings and
/// dictionaries skipped as `Other`).
fn tokens(s: &[u8]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let b = s[i];
        if b.is_ascii_whitespace() || b == 0 {
            i += 1;
        } else if b == b'%' {
            while i < s.len() && s[i] != b'\n' && s[i] != b'\r' {
                i += 1;
            }
        } else if b == b'/' {
            i += 1;
            let mut name = Vec::new();
            while i < s.len() && !s[i].is_ascii_whitespace() && !is_delim(s[i]) {
                if s[i] == b'#' && i + 2 < s.len() {
                    if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&s[i + 1..i + 3]).unwrap_or("x"), 16) {
                        name.push(v);
                        i += 3;
                        continue;
                    }
                }
                name.push(s[i]);
                i += 1;
            }
            out.push(Tok::Name(name));
        } else if b == b'(' {
            let mut depth = 0;
            while i < s.len() {
                match s[i] {
                    b'\\' => i += 1,
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            out.push(Tok::Other);
        } else if b == b'<' {
            if s.get(i + 1) == Some(&b'<') {
                i += 2;
            } else {
                while i < s.len() && s[i] != b'>' {
                    i += 1;
                }
                i += 1;
            }
            out.push(Tok::Other);
        } else if is_delim(b) {
            i += 1;
            out.push(Tok::Other);
        } else {
            let st = i;
            while i < s.len() && !s[i].is_ascii_whitespace() && !is_delim(s[i]) {
                i += 1;
            }
            let t = String::from_utf8_lossy(&s[st..i]).into_owned();
            if t.parse::<f64>().is_ok() {
                out.push(Tok::Num(t));
            } else {
                out.push(Tok::Op(t));
            }
        }
    }
    out
}

/// What a default appearance string (`/DA`) sets: the font resource name
/// and size (`Tf`) and the fill colour (`g`, `rg`, `k`). Names may follow
/// operands without a space (`0 g/Helv 10 Tf`) and have `#XX` escapes.
pub fn parse_da(s: &str) -> Da {
    let mut da = Da { font: b"Helv".to_vec(), size: 0.0, color: "0 g".into() };
    let mut stack: Vec<Tok> = Vec::new();
    for tok in tokens(s.as_bytes()) {
        let Tok::Op(op) = &tok else {
            stack.push(tok);
            continue;
        };
        let n = stack.len();
        match op.as_str() {
            "Tf" if n >= 2 => {
                if let (Tok::Name(f), Tok::Num(sz)) = (&stack[n - 2], &stack[n - 1]) {
                    da.font = f.clone();
                    da.size = sz.parse::<f64>().unwrap_or(0.0).abs();
                }
            }
            "g" | "rg" | "k" => {
                let k = match op.as_str() {
                    "g" => 1,
                    "rg" => 3,
                    _ => 4,
                };
                if n >= k {
                    let nums: Option<Vec<&str>> =
                        stack[n - k..].iter().map(|t| if let Tok::Num(v) = t { Some(v.as_str()) } else { None }).collect();
                    if let Some(nums) = nums {
                        da.color = format!("{} {op}", nums.join(" "));
                    }
                }
            }
            _ => {}
        }
        stack.clear();
    }
    da
}

/// Inherited field attributes (PDF 32000 12.7.4.1).
#[derive(Clone, Default)]
struct Inherited {
    ft: Option<Vec<u8>>,
    ff: u32,
    v: Option<Obj>,
    da: Option<String>,
    q: u8,
    opt: Option<Obj>,
    max_len: Option<usize>,
    ti: Option<usize>,
    i: Option<Obj>,
    dv: Option<Obj>,
}

const MAX_DEPTH: u32 = 32;
const MAX_FIELDS: usize = 20_000;

pub(crate) fn obj_str(o: Option<&Obj>) -> Option<String> {
    match o? {
        Obj::Str(s) => Some(decode_text(s)),
        Obj::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        _ => None,
    }
}

pub(crate) fn num(out: &mut String, v: f64) {
    let mut b = Vec::new();
    crate::obj::write_real(&mut b, v);
    out.push_str(std::str::from_utf8(&b).unwrap_or("0"));
}

pub(crate) fn color_ops(o: Option<&Obj>, stroke: bool) -> Option<String> {
    let Obj::Array(a) = o? else { return None };
    let v: Vec<f64> = a.iter().filter_map(Obj::as_f64).collect();
    let mut s = String::new();
    for x in &v {
        num(&mut s, *x);
        s.push(' ');
    }
    let op = match (v.len(), stroke) {
        (1, false) => "g",
        (1, true) => "G",
        (3, false) => "rg",
        (3, true) => "RG",
        (4, false) => "k",
        (4, true) => "K",
        _ => return None,
    };
    s.push_str(op);
    Some(s)
}

/// Whether `doc` has an interactive form with fields: a lookup in the
/// catalog, without reading the field tree.
pub fn has_form(doc: &pdfrust_scene::Document) -> bool {
    use hayro_syntax::object::{Array, Dict as HDict};
    let xref = doc.pdf().xref();
    let Some(catalog) = xref.get::<HDict<'_>>(xref.root_id()) else { return false };
    catalog
        .get::<HDict<'_>>(b"AcroForm")
        .and_then(|af| af.get::<Array<'_>>(b"Fields"))
        .is_some_and(|f| f.raw_iter().next().is_some())
}

impl EditSession {
    /// The document's form (read on first use; empty without one).
    pub fn forms(&mut self) -> &Forms {
        if self.forms.is_none() {
            let f = self.read_forms();
            self.forms = Some(f);
        }
        self.forms.as_ref().unwrap()
    }

    /// Read the field tree again (after the tree itself changed: fields
    /// flattened, made or deleted), keeping the session's form settings.
    pub(crate) fn reload_forms(&mut self) {
        let settings = self.forms.as_ref().map(|f| f.settings.clone()).unwrap_or_default();
        let mut f = self.read_forms();
        f.settings = settings;
        self.forms = Some(f);
    }

    /// The index of the field named `name` (fully qualified).
    pub fn field_by_name(&mut self, name: &str) -> Option<usize> {
        self.forms().index_of(name)
    }

    pub(crate) fn settings_mut(&mut self) -> &mut FormSettings {
        self.forms();
        &mut self.forms.as_mut().unwrap().settings
    }

    /// The session's form settings (calculations on or off, the XFA save
    /// mode), to restore in a session made again.
    pub fn session_settings(&mut self) -> SessionSettings {
        let s = self.settings_mut();
        SessionSettings { calculate: s.calculate, xfa: s.xfa }
    }

    /// Restore settings taken with [`EditSession::session_settings`] in a
    /// new session of the same document (before its edits are replayed):
    /// calculations are switched as they were, and an XFA save mode other
    /// than `Keep` is applied again as [`EditSession::set_xfa_save_mode`]
    /// does (`Remove` removes `/XFA` again, `UpdateDatasets` writes the
    /// values, and after every later change). Nothing is applied when the
    /// session already has the mode.
    pub fn restore_session_settings(&mut self, settings: &SessionSettings) -> Result<(), crate::xfa::XfaError> {
        self.settings_mut().calculate = settings.calculate;
        if self.settings_mut().xfa != settings.xfa {
            self.set_xfa_save_mode(settings.xfa)?;
        }
        Ok(())
    }

    /// The settings as they are, for [`crate::session::Changes`].
    pub(crate) fn current_settings(&self) -> Option<FormSettings> {
        self.forms.as_ref().map(|f| f.settings.clone())
    }

    /// Whether the document has an interactive form with fields. Cheap (a
    /// lookup in the catalog); does not read the field tree.
    pub fn has_form(&self) -> bool {
        if let Some(f) = &self.forms {
            return !f.is_empty();
        }
        let Some(catalog) = self.get_dict(self.trailer.root) else { return false };
        let Some(Obj::Dict(af)) = catalog.get("AcroForm").and_then(|a| self.resolve(a)) else { return false };
        matches!(af.get("Fields").and_then(|f| self.resolve(f)), Some(Obj::Array(a)) if !a.is_empty())
    }

    /// `d[key]`, resolved.
    pub(crate) fn val(&self, d: &Dict, key: &str) -> Option<Obj> {
        d.get(key).and_then(|v| self.resolve(v)).filter(|v| !matches!(v, Obj::Null))
    }

    pub(crate) fn val_num(&self, d: &Dict, key: &str) -> Option<f64> {
        self.val(d, key).and_then(|v| v.as_f64())
    }

    pub(crate) fn val_name(&self, d: &Dict, key: &str) -> Option<Vec<u8>> {
        match self.val(d, key)? {
            Obj::Name(n) => Some(n),
            _ => None,
        }
    }

    /// The form dictionary: (its object, or the catalog's when it is
    /// direct; the dictionary).
    pub(crate) fn acro_form(&self) -> Option<(Id, bool, Dict)> {
        let catalog = self.get_dict(self.trailer.root)?;
        match catalog.get("AcroForm")? {
            Obj::Ref(n, g) => Some(((*n, *g), true, self.get_dict((*n, *g))?)),
            Obj::Dict(d) => Some((self.trailer.root, false, d.clone())),
            _ => None,
        }
    }

    pub(crate) fn read_forms(&self) -> Forms {
        let mut forms = Forms { by_page: vec![Vec::new(); self.pages.len()], ..Default::default() };
        let Some((_, _, af)) = self.acro_form() else { return forms };
        if let Some(Obj::Dict(dr)) = self.val(&af, "DR") {
            if let Some(Obj::Dict(f)) = self.val(&dr, "Font") {
                forms.dr_fonts = f;
            }
        }
        forms.default_da = obj_str(self.val(&af, "DA").as_ref());
        forms.need_appearances = matches!(self.val(&af, "NeedAppearances"), Some(Obj::Bool(true)));
        let Some(Obj::Array(roots)) = self.val(&af, "Fields") else { return forms };
        // Which page every annotation is on (widgets need not have /P).
        let mut page_of: HashMap<u32, (usize, usize)> = HashMap::new();
        for page in 0..self.pages.len() {
            for (i, a) in self.page_annots(page).iter().enumerate() {
                if let Some(id) = a.as_ref_id() {
                    page_of.entry(id.0).or_insert((page, i));
                }
            }
        }
        let q = self.val_num(&af, "Q").unwrap_or(0.0).clamp(0.0, 2.0) as u8;
        let inh = Inherited { da: forms.default_da.clone(), q, ..Default::default() };
        let mut visited = HashSet::new();
        for r in &roots {
            if let Some(id) = r.as_ref_id() {
                self.walk(id, &inh, "", 0, &mut visited, &mut forms.fields);
            }
        }
        // Widgets by page, in /Annots order.
        let mut placed: Vec<(usize, usize, usize, usize)> = Vec::new();
        for (fi, f) in forms.fields.iter_mut().enumerate() {
            for (wi, w) in f.widgets.iter_mut().enumerate() {
                if let Some(&(page, order)) = page_of.get(&w.id.0) {
                    w.page = Some(page);
                    placed.push((page, order, fi, wi));
                }
            }
        }
        placed.sort();
        for (page, _, fi, wi) in placed {
            forms.by_page[page].push((fi, wi));
        }
        forms
    }

    fn walk(&self, id: Id, inh: &Inherited, prefix: &str, depth: u32, visited: &mut HashSet<u32>, out: &mut Vec<Field>) {
        if depth > MAX_DEPTH || out.len() >= MAX_FIELDS || !visited.insert(id.0) {
            return;
        }
        let Some(d) = self.get_dict(id) else { return };
        let mut inh = inh.clone();
        if let Some(ft) = self.val_name(&d, "FT") {
            inh.ft = Some(ft);
        }
        if let Some(ff) = self.val_num(&d, "Ff") {
            inh.ff = ff as i64 as u32;
        }
        if let Some(v) = self.val(&d, "V") {
            inh.v = Some(v);
        }
        if let Some(da) = obj_str(self.val(&d, "DA").as_ref()) {
            inh.da = Some(da);
        }
        if let Some(q) = self.val_num(&d, "Q") {
            inh.q = q.clamp(0.0, 2.0) as u8;
        }
        if let Some(o) = self.val(&d, "Opt") {
            inh.opt = Some(o);
        }
        if let Some(m) = self.val_num(&d, "MaxLen") {
            inh.max_len = Some(m.max(0.0) as usize);
        }
        if let Some(t) = self.val_num(&d, "TI") {
            inh.ti = Some(t.max(0.0) as usize);
        }
        if let Some(i) = self.val(&d, "I") {
            inh.i = Some(i);
        }
        if let Some(dv) = self.val(&d, "DV") {
            inh.dv = Some(dv);
        }
        let tooltip = obj_str(self.val(&d, "TU").as_ref());
        let partial = obj_str(self.val(&d, "T").as_ref());
        let name = match (&partial, prefix.is_empty()) {
            (Some(t), true) => t.clone(),
            (Some(t), false) => format!("{prefix}.{t}"),
            (None, _) => prefix.to_owned(),
        };
        let kids: Vec<Id> = match self.val(&d, "Kids") {
            Some(Obj::Array(a)) => a.iter().filter_map(Obj::as_ref_id).collect(),
            _ => Vec::new(),
        };
        let mut widgets = Vec::new();
        for &k in &kids {
            let Some(kd) = self.get_dict(k) else { continue };
            if kd.get("T").is_some() || kd.get("Kids").is_some() && kd.name("Subtype") != Some(b"Widget") {
                self.walk(k, &inh, &name, depth + 1, visited, out);
            } else {
                widgets.push(self.widget(k, &kd));
            }
        }
        if kids.is_empty() && (self.val_name(&d, "Subtype").as_deref() == Some(b"Widget") || d.get("Rect").is_some()) {
            widgets.push(self.widget(id, &d));
        }
        if widgets.is_empty() {
            return;
        }
        let kind = match inh.ft.as_deref() {
            Some(b"Tx") => FieldKind::Text,
            Some(b"Btn") if inh.ff & flags::PUSHBUTTON != 0 => FieldKind::PushButton,
            Some(b"Btn") if inh.ff & flags::RADIO != 0 => FieldKind::Radio,
            Some(b"Btn") => FieldKind::CheckBox,
            Some(b"Ch") if inh.ff & flags::COMBO != 0 => FieldKind::Combo,
            Some(b"Ch") => FieldKind::List,
            Some(b"Sig") => FieldKind::Signature,
            _ => return,
        };
        let mut values: Vec<String> = match &inh.v {
            Some(Obj::Array(a)) => a.iter().filter_map(|o| obj_str(self.resolve(o).as_ref())).collect(),
            Some(v) => obj_str(Some(v)).into_iter().collect(),
            None => Vec::new(),
        };
        let value = match (&inh.v, kind) {
            (Some(_), FieldKind::Signature) => String::new(),
            (Some(_), _) => values.first().cloned().unwrap_or_default(),
            (None, FieldKind::CheckBox | FieldKind::Radio) => widgets
                .iter()
                .find_map(|w: &Widget| w.state.as_ref().filter(|s| s.as_slice() != b"Off"))
                .map_or_else(|| "Off".to_owned(), |s| String::from_utf8_lossy(s).into_owned()),
            (None, _) => String::new(),
        };
        let options: Vec<(String, String)> = match &inh.opt {
            Some(Obj::Array(a)) if matches!(kind, FieldKind::CheckBox | FieldKind::Radio) => a
                .iter()
                .enumerate()
                .filter_map(|(i, o)| {
                    let export = obj_str(self.resolve(o).as_ref())?;
                    let state = widgets
                        .get(i)
                        .and_then(|w: &Widget| w.on_state.as_ref())
                        .map_or_else(|| i.to_string(), |s| String::from_utf8_lossy(s).into_owned());
                    Some((state, export))
                })
                .collect(),
            Some(Obj::Array(a)) => a
                .iter()
                .filter_map(|o| match self.resolve(o)? {
                    Obj::Array(pair) if pair.len() >= 2 => {
                        Some((obj_str(self.resolve(&pair[0]).as_ref())?, obj_str(self.resolve(&pair[1]).as_ref())?))
                    }
                    o => {
                        let s = obj_str(Some(&o))?;
                        Some((s.clone(), s))
                    }
                })
                .collect(),
            _ => Vec::new(),
        };
        // A list box's selection by index (/I) when /V does not say.
        if values.is_empty() && kind == FieldKind::List {
            if let Some(Obj::Array(i)) = &inh.i {
                values = i.iter().filter_map(Obj::as_f64).filter_map(|k| options.get(k as usize)).map(|(e, _)| e.clone()).collect();
            }
        }
        let value = if value.is_empty() { values.first().cloned().unwrap_or_default() } else { value };
        let signed = kind == FieldKind::Signature && matches!(inh.v, Some(Obj::Dict(_)));
        let default_values: Vec<String> = match &inh.dv {
            Some(Obj::Array(a)) => a.iter().filter_map(|o| obj_str(self.resolve(o).as_ref())).collect(),
            Some(v) if kind != FieldKind::Signature => obj_str(Some(v)).into_iter().collect(),
            _ => Vec::new(),
        };
        out.push(Field {
            tooltip,
            default_values,
            id,
            name,
            kind,
            flags: inh.ff,
            value,
            values,
            da: inh.da.clone(),
            quadding: inh.q,
            options,
            max_len: inh.max_len,
            top_index: inh.ti.unwrap_or(0),
            signed,
            widgets,
        });
    }

    fn widget(&self, id: Id, d: &Dict) -> Widget {
        let rect = match self.val(d, "Rect") {
            Some(Obj::Array(a)) => {
                let v: Vec<f64> = a.iter().filter_map(|x| self.resolve(x).and_then(|x| x.as_f64())).collect();
                if v.len() == 4 {
                    [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])]
                } else {
                    [0.0; 4]
                }
            }
            _ => [0.0; 4],
        };
        let normal = match self.val(d, "AP") {
            Some(Obj::Dict(ap)) => self.val(&ap, "N"),
            _ => None,
        };
        let on_state = match &normal {
            Some(Obj::Dict(n)) => n.0.iter().map(|(k, _)| k.clone()).find(|k| k.as_slice() != b"Off"),
            _ => None,
        };
        let flags = self.val_num(d, "F").unwrap_or(0.0) as u32;
        Widget {
            id,
            page: None,
            rect,
            on_state,
            state: self.val_name(d, "AS"),
            hidden: flags & (2 | 32) != 0,
            has_appearance: self.has_normal_appearance(d),
        }
    }

    /// Whether a widget dictionary has a normal appearance (`/AP /N`: a
    /// stream, or a dictionary of states). A stream of the file reads as
    /// `Null` through `get` (streams are not copied), so the reference is
    /// checked, not its value.
    pub(crate) fn has_normal_appearance(&self, d: &Dict) -> bool {
        let Some(Obj::Dict(ap)) = self.val(d, "AP") else { return false };
        match ap.get("N") {
            Some(Obj::Ref(n, g)) => self.get((*n, *g)).is_some(),
            Some(Obj::Dict(_)) => true,
            _ => false,
        }
    }

    /// The editable widget under `p` (page space) of `page`: (field, widget).
    pub fn widget_at(&mut self, page: usize, p: Point) -> Option<(usize, usize)> {
        let geo = *self.pages.get(page)?;
        let forms = self.forms();
        forms.by_page.get(page)?.iter().rev().copied().find(|&(f, w)| {
            let field = &forms.fields[f];
            let widget = &field.widgets[w];
            !widget.hidden && field.editable() && geo.user_rect_to_page(widget.rect).contains(p)
        })
    }

    /// [`EditSession::widget_at`], push buttons included (`widget_at`
    /// finds only widgets whose value can be changed): the widget under `p`
    /// that a click acts on.
    pub fn interactive_widget_at(&mut self, page: usize, p: Point) -> Option<(usize, usize)> {
        let geo = *self.pages.get(page)?;
        let forms = self.forms();
        forms.by_page.get(page)?.iter().rev().copied().find(|&(f, w)| {
            let field = &forms.fields[f];
            let widget = &field.widgets[w];
            let clickable = field.editable() || (field.kind == FieldKind::PushButton && !field.read_only());
            !widget.hidden && clickable && geo.user_rect_to_page(widget.rect).contains(p)
        })
    }

    /// How widget `widget` of `field` looks: its border and background
    /// colours (`/MK /BC`, `/BG`; grey and CMYK as RGB), border width
    /// (`/BS /W`, 1 by default), and a push button's caption (`/MK /CA`).
    pub fn widget_look(&mut self, field: usize, widget: usize) -> Option<WidgetLook> {
        let id = self.forms().fields.get(field)?.widgets.get(widget)?.id;
        let kind = self.forms().fields[field].kind;
        let wd = self.get_dict(id)?;
        let mk = match self.val(&wd, "MK") {
            Some(Obj::Dict(m)) => m,
            _ => Dict::new(),
        };
        let border_width = match self.val(&wd, "BS") {
            Some(Obj::Dict(bs)) => self.val_num(&bs, "W").unwrap_or(1.0),
            _ => 1.0,
        };
        Some(WidgetLook {
            border_color: rgb_of(self.val(&mk, "BC").as_ref()),
            background: rgb_of(self.val(&mk, "BG").as_ref()),
            border_width,
            caption: if kind == FieldKind::PushButton { obj_str(self.val(&mk, "CA").as_ref()) } else { None },
        })
    }

    /// Page and page-space rectangle of a widget.
    pub fn widget_rect(&mut self, field: usize, widget: usize) -> Option<(usize, Rect)> {
        let w = self.forms().fields.get(field)?.widgets.get(widget)?.clone();
        let page = w.page?;
        Some((page, self.pages.get(page)?.user_rect_to_page(w.rect)))
    }

    /// The editable widgets in tab order: by page, then in the page's tab
    /// order (see [`EditSession::page_tab_order`]).
    pub fn tab_order(&mut self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for page in 0..self.pages.len() {
            let order = self.page_tab_order(page);
            let forms = self.forms();
            out.extend(order.into_iter().filter(|&(f, w)| forms.fields[f].editable() && !forms.fields[f].widgets[w].hidden));
        }
        out
    }

    /// The page's `/Tabs`: `R` rows, `C` columns, `S` structure; `None`
    /// when it has none (the order of `/Annots`).
    pub fn page_tabs(&self, page: usize) -> Option<TabOrder> {
        let d = self.get_dict(self.pages.get(page)?.id)?;
        match self.val_name(&d, "Tabs")?.as_slice() {
            b"R" => Some(TabOrder::Rows),
            b"C" => Some(TabOrder::Columns),
            b"S" => Some(TabOrder::Structure),
            b"W" | b"A" => Some(TabOrder::Annotations),
            _ => None,
        }
    }

    /// Every widget of `page` (hidden ones too) in the page's tab order:
    /// rows (top to bottom as shown, then left to right), columns (left to
    /// right, then top to bottom), structure (the order of the structure
    /// tree's object references, the others after them in `/Annots`
    /// order), or `/Annots` order.
    pub fn page_tab_order(&mut self, page: usize) -> Vec<(usize, usize)> {
        let Some(geo) = self.pages.get(page).copied() else { return Vec::new() };
        let tabs = self.page_tabs(page);
        let structure = if tabs == Some(TabOrder::Structure) { self.structure_order(page) } else { Vec::new() };
        let forms = self.forms();
        let mut list: Vec<(usize, usize)> = forms.by_page.get(page).cloned().unwrap_or_default();
        let rect = |&(f, w): &(usize, usize)| geo.user_rect_to_page(forms.fields[f].widgets[w].rect);
        match tabs {
            Some(TabOrder::Rows) => list.sort_by(|a, b| {
                let (ra, rb) = (rect(a), rect(b));
                ra.y0.round().total_cmp(&rb.y0.round()).then(ra.x0.total_cmp(&rb.x0))
            }),
            Some(TabOrder::Columns) => list.sort_by(|a, b| {
                let (ra, rb) = (rect(a), rect(b));
                ra.x0.round().total_cmp(&rb.x0.round()).then(ra.y0.total_cmp(&rb.y0))
            }),
            Some(TabOrder::Structure) if !structure.is_empty() => {
                let key = |&(f, w): &(usize, usize)| {
                    let id = forms.fields[f].widgets[w].id;
                    structure.iter().position(|s| *s == id).unwrap_or(usize::MAX)
                };
                // Stable: widgets outside the structure keep /Annots order.
                list.sort_by_key(key);
            }
            _ => {}
        }
        list
    }

    /// Widget objects in the order the structure tree refers to them
    /// (`/StructTreeRoot`, depth first, `/OBJR` entries), for `page`.
    fn structure_order(&self, page: usize) -> Vec<Id> {
        let mut out = Vec::new();
        let Some(catalog) = self.get_dict(self.trailer.root) else { return out };
        let Some(root) = catalog.get("StructTreeRoot").cloned() else { return out };
        let page_id = self.pages[page].id;
        let mut stack = vec![(root, 0u32)];
        let mut seen = HashSet::new();
        let mut steps = 0;
        while let Some((o, depth)) = stack.pop() {
            steps += 1;
            if steps > 200_000 || depth > 64 {
                break;
            }
            if let Some(id) = o.as_ref_id() {
                if !seen.insert(id.0) {
                    continue;
                }
            }
            match self.resolve(&o) {
                Some(Obj::Dict(d)) => {
                    if d.name("Type") == Some(b"OBJR") {
                        let on_page = d.get("Pg").and_then(Obj::as_ref_id).is_none_or(|p| p == page_id);
                        if let (Some(id), true) = (d.get("Obj").and_then(Obj::as_ref_id), on_page) {
                            out.push(id);
                        }
                        continue;
                    }
                    if let Some(k) = d.get("K") {
                        match k {
                            Obj::Array(a) => stack.extend(a.iter().rev().map(|x| (x.clone(), depth + 1))),
                            other => stack.push((other.clone(), depth + 1)),
                        }
                    }
                }
                Some(Obj::Array(a)) => stack.extend(a.iter().rev().map(|x| (x.clone(), depth + 1))),
                _ => {}
            }
        }
        out
    }

    /// What a field allows (for the editor: password input, a file name,
    /// spell checking, ...).
    pub fn field_constraints(&mut self, field: usize) -> Option<FieldConstraints> {
        let f = self.forms().fields.get(field)?.clone();
        let fl = f.flags;
        let text = f.kind == FieldKind::Text;
        let choice = matches!(f.kind, FieldKind::Combo | FieldKind::List);
        Some(FieldConstraints {
            read_only: f.read_only(),
            required: fl & flags::REQUIRED != 0,
            no_export: fl & flags::NO_EXPORT != 0,
            max_len: if text { f.max_len } else { None },
            multiline: f.multiline(),
            password: f.password(),
            file_select: text && fl & flags::FILE_SELECT != 0,
            spell_check: (text || f.editable_combo()) && fl & flags::DO_NOT_SPELL_CHECK == 0,
            scroll: text && fl & flags::DO_NOT_SCROLL == 0,
            comb: f.comb(),
            rich_text: text && fl & flags::RICH_TEXT != 0,
            commit_on_change: choice && fl & (1 << 26) != 0,
        })
    }

    /// Required fields (`Ff` bit 2) that have no value: empty text, no
    /// selection, a check box or radio group that is off, an unsigned
    /// signature field.
    pub fn unfilled_required(&mut self) -> Vec<usize> {
        let forms = self.forms();
        forms
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| f.flags & flags::REQUIRED != 0)
            .filter(|(_, f)| match f.kind {
                FieldKind::PushButton => false,
                FieldKind::Signature => !f.signed,
                FieldKind::CheckBox | FieldKind::Radio => f.value.is_empty() || f.value == "Off",
                FieldKind::List => f.values.is_empty() && f.value.is_empty(),
                _ => f.value.trim().is_empty(),
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// The limits a committed text value must keep: `DoNotScroll` (the text
    /// must fit the widget at the field's font size; an automatic size
    /// always fits).
    pub(crate) fn check_limits(&mut self, f: &Field, value: &str) -> Result<(), String> {
        if f.kind != FieldKind::Text || f.flags & flags::DO_NOT_SCROLL == 0 || f.comb() {
            return Ok(());
        }
        let Some(w) = f.widgets.first() else { return Ok(()) };
        let da = parse_da(f.da.as_deref().unwrap_or("/Helv 0 Tf 0 g"));
        if da.size <= 0.0 {
            return Ok(());
        }
        let (std, existing) = self.field_font(&da);
        let enc = Encoder::for_texts(&[value], std, existing);
        let (rw, rh) = (w.rect[2] - w.rect[0], w.rect[3] - w.rect[1]);
        let inner_w = (rw - 2.0 - 4.0).max(1.0);
        let inner_h = (rh - 2.0).max(1.0);
        let fits = if f.multiline() {
            let lines: usize = value.split('\n').map(|p| wrap(&enc, p, da.size, inner_w).len()).sum();
            lines as f64 * da.size * 1.15 <= inner_h + 0.5
        } else {
            enc.measure(value) * da.size / 1000.0 <= inner_w + 0.5
        };
        if fits {
            Ok(())
        } else {
            Err("The text does not fit the field (it does not scroll)".into())
        }
    }

    /// Set the value of a text, combo or list field (for a choice field the
    /// export value; a combo box that is not editable takes one of its
    /// options, or the displayed text of one) and regenerate its
    /// appearance. The text is NFC-normalized.
    pub fn set_field_value(&mut self, field: usize, value: &str) -> Result<(), String> {
        self.set_field_values(field, &[value])
    }

    /// Select `values` (export values) in a list box (several only with
    /// `MultiSelect`); for other fields the same as `set_field_value` with
    /// the first.
    ///
    /// The field's recognized keystroke and validation scripts (`/AA /K`,
    /// `/V`: number, percent, date, time, special formats, ranges) check
    /// the value first: an `Err` then says why it is refused and nothing
    /// changes. Afterwards the form's calculations run (see
    /// [`EditSession::recalculate`]).
    pub fn set_field_values(&mut self, field: usize, values: &[&str]) -> Result<(), String> {
        self.check_fill()?;
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        if !f.editable() || !matches!(f.kind, FieldKind::Text | FieldKind::Combo | FieldKind::List) {
            return Err("this field cannot be changed".into());
        }
        let committed: Vec<String> = match (f.kind, values.first()) {
            (FieldKind::Text | FieldKind::Combo, Some(v)) => vec![self.commit_value(field, v)?],
            _ => values.iter().map(|v| v.to_string()).collect(),
        };
        let refs: Vec<&str> = committed.iter().map(String::as_str).collect();
        if self.write_field_values(field, &refs)? {
            self.after_value_change(field);
        }
        Ok(())
    }

    /// Write the value of a text or choice field and its appearance, as
    /// [`EditSession::set_field_values`] does, but without the scripts and
    /// the check that the user may change it (imports, resets and
    /// calculations write read-only fields too). True when it changed.
    pub(crate) fn write_field_values(&mut self, field: usize, values: &[&str]) -> Result<bool, String> {
        self.check_fill()?;
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        if !matches!(f.kind, FieldKind::Text | FieldKind::Combo | FieldKind::List) {
            return Err("this field does not take a text value".into());
        }
        let mut chosen: Vec<String> = Vec::new();
        for v in values.iter().take(if f.multi_select() { usize::MAX } else { 1 }) {
            let v = nfc(v);
            let v = match f.kind {
                FieldKind::Text => match f.max_len {
                    Some(n) => v.chars().take(n).collect(),
                    None => v,
                },
                _ if f.options.is_empty() || f.editable_combo() || f.options.iter().any(|(e, _)| *e == v) => v,
                // The displayed text of an option.
                _ => match f.options.iter().find(|(_, d)| *d == v) {
                    Some((e, _)) => e.clone(),
                    None => return Err(format!("\"{v}\" is not one of the field's options")),
                },
            };
            if !chosen.contains(&v) {
                chosen.push(v);
            }
        }
        if f.kind != FieldKind::List && chosen.is_empty() {
            chosen.push(String::new());
        }
        let value = chosen.first().cloned().unwrap_or_default();
        if chosen == f.values || (f.values.is_empty() && chosen.len() == 1 && value == f.value) {
            return Ok(false);
        }
        let mut d = self.get_dict(f.id).ok_or("the field is missing")?;
        match chosen.len() {
            0 => {
                d.remove("V");
            }
            1 => d.set("V", Obj::text(&value)),
            _ => d.set("V", Obj::Array(chosen.iter().map(|v| Obj::text(v)).collect())),
        }
        // A rich-text value would win over /V in readers that show it.
        d.remove("RV");
        if f.kind == FieldKind::List {
            let mut idx: Vec<i64> =
                chosen.iter().filter_map(|v| f.options.iter().position(|(e, _)| e == v)).map(|i| i as i64).collect();
            idx.sort_unstable();
            if idx.is_empty() {
                d.remove("I");
            } else {
                d.set("I", Obj::Array(idx.into_iter().map(Obj::Int).collect()));
            }
        }
        self.put(f.id, Obj::Dict(d));
        let mut f2 = f.clone();
        f2.value = value;
        f2.values = if f.kind == FieldKind::Text { Vec::new() } else { chosen };
        if f.kind == FieldKind::Text {
            f2.values = vec![f2.value.clone()];
        }
        for w in &f.widgets {
            self.regenerate(&f2, w)?;
            if let Some(p) = w.page {
                self.touch(p);
            }
        }
        if let Some(forms) = &mut self.forms {
            let ff = &mut forms.fields[field];
            ff.value = f2.value;
            ff.values = f2.values;
            for w in &mut ff.widgets {
                w.has_appearance = true;
            }
        }
        Ok(true)
    }

    /// What a click on widget `widget` does: a check box turns over; a
    /// radio button turns on, or off when it is on and the field allows
    /// that (no `NoToggleToOff`).
    pub fn toggle_field(&mut self, field: usize, widget: usize) -> Result<(), String> {
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        let on = match f.kind {
            FieldKind::Radio => !f.is_on(widget) || f.flags & flags::NO_TOGGLE_TO_OFF != 0,
            _ => !f.is_on(widget),
        };
        self.set_field_checked(field, widget, on)
    }

    /// Turn a check box on or off, or choose a radio button (`on`; a radio
    /// button can be turned off only without `NoToggleToOff`). Widgets with
    /// the same "on" state as the chosen one turn on with it for check
    /// boxes, and for radio buttons with `RadiosInUnison`; other radio
    /// buttons of the field turn off.
    pub fn set_field_checked(&mut self, field: usize, widget: usize, on: bool) -> Result<(), String> {
        self.check_fill()?;
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        if !f.editable() || !matches!(f.kind, FieldKind::CheckBox | FieldKind::Radio) {
            return Err("this field cannot be changed".into());
        }
        if f.kind == FieldKind::Radio && !on && f.flags & flags::NO_TOGGLE_TO_OFF != 0 {
            return Ok(());
        }
        let before = f.value.clone();
        self.write_checked(field, widget, on)?;
        if self.forms().fields[field].value != before {
            self.after_value_change(field);
        }
        Ok(())
    }

    /// Set a check box or radio button field to `value`: a state name or
    /// an export value of one of its widgets (`Off` or empty: nothing on).
    /// Without the user checks (see [`EditSession::write_field_values`]).
    /// True when it changed.
    pub(crate) fn write_button_value(&mut self, field: usize, value: &str) -> Result<bool, String> {
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        if !matches!(f.kind, FieldKind::CheckBox | FieldKind::Radio) {
            return Err("this field is not a check box or radio button".into());
        }
        let before = f.value.clone();
        if value.is_empty() || value == "Off" {
            if before == "Off" && (0..f.widgets.len()).all(|w| !f.is_on(w)) {
                return Ok(false);
            }
            let w = (0..f.widgets.len()).find(|&w| f.is_on(w)).unwrap_or(0);
            if f.widgets.is_empty() {
                return Ok(false);
            }
            self.write_checked(field, w, false)?;
        } else {
            let w = (0..f.widgets.len())
                .find(|&w| f.widgets[w].on_state.as_deref() == Some(value.as_bytes()))
                .or_else(|| (0..f.widgets.len()).find(|&w| f.export_value(w).as_deref() == Some(value)))
                .ok_or_else(|| format!("\"{value}\" is not a state of the field"))?;
            if f.is_on(w) && f.widgets[w].on_state.as_deref() == Some(f.value.as_bytes()) {
                return Ok(false);
            }
            self.write_checked(field, w, true)?;
        }
        Ok(self.forms().fields[field].value != before)
    }

    /// The body of [`EditSession::set_field_checked`] (no user checks, no
    /// calculations).
    pub(crate) fn write_checked(&mut self, field: usize, widget: usize, on: bool) -> Result<(), String> {
        self.check_fill()?;
        let f = self.forms().fields.get(field).cloned().ok_or("no such field")?;
        let w = f.widgets.get(widget).ok_or("no such widget")?.clone();
        let on_state = match &w.on_state {
            Some(s) => s.clone(),
            None => {
                self.make_check_appearance(&w)?;
                b"Yes".to_vec()
            }
        };
        let unison = f.kind == FieldKind::CheckBox || f.flags & flags::RADIOS_IN_UNISON != 0;
        let value = if on { on_state.clone() } else { b"Off".to_vec() };
        let mut d = self.get_dict(f.id).ok_or("the field is missing")?;
        d.set("V", Obj::Name(value.clone()));
        self.put(f.id, Obj::Dict(d));
        let mut states = Vec::new();
        for (i, kw) in f.widgets.iter().enumerate() {
            let kw_on = kw.on_state.clone().or_else(|| (i == widget).then(|| b"Yes".to_vec()));
            let together = i == widget || (unison && kw_on.as_deref() == Some(on_state.as_slice()));
            let st = if on && together { on_state.clone() } else { b"Off".to_vec() };
            let mut wd = self.get_dict(kw.id).ok_or("a widget is missing")?;
            wd.set("AS", Obj::Name(st.clone()));
            self.put(kw.id, Obj::Dict(wd));
            if let Some(p) = kw.page {
                self.touch(p);
            }
            states.push((st, kw_on));
        }
        if let Some(forms) = &mut self.forms {
            let ff = &mut forms.fields[field];
            ff.value = String::from_utf8_lossy(&value).into_owned();
            for (kw, (st, kw_on)) in ff.widgets.iter_mut().zip(states) {
                kw.state = Some(st);
                if kw_on.is_some() && kw.on_state.is_none() {
                    kw.has_appearance = true;
                }
                kw.on_state = kw_on;
            }
        }
        Ok(())
    }

    /// Give a check box without appearances a simple pair (a check mark
    /// for `/Yes`, nothing for `/Off`).
    pub(crate) fn make_check_appearance(&mut self, w: &Widget) -> Result<(), String> {
        let (wd_w, wd_h) = (w.rect[2] - w.rect[0], w.rect[3] - w.rect[1]);
        let bbox = Rect::new(0.0, 0.0, wd_w, wd_h);
        let mut c = String::from("q 0 g 0 G ");
        let s = wd_w.min(wd_h);
        let (ox, oy) = ((wd_w - s) * 0.5, (wd_h - s) * 0.5);
        let p = |x: f64, y: f64, out: &mut String| {
            num(out, ox + x * s);
            out.push(' ');
            num(out, oy + y * s);
            out.push(' ');
        };
        num(&mut c, (s * 0.1).max(0.8));
        c.push_str(" w 1 J 1 j ");
        p(0.2, 0.52, &mut c);
        c.push_str("m ");
        p(0.42, 0.28, &mut c);
        c.push_str("l ");
        p(0.8, 0.75, &mut c);
        c.push_str("l S Q\n");
        let yes = self.add(form_xobject(bbox, None, Dict::new(), c));
        let off = self.add(form_xobject(bbox, None, Dict::new(), String::new()));
        let mut d = self.get_dict(w.id).ok_or("a widget is missing")?;
        let mut ap = match self.val(&d, "AP") {
            Some(Obj::Dict(ap)) => ap,
            _ => Dict::new(),
        };
        ap.set("N", Obj::Dict(Dict::new().with("Yes", Obj::reference(yes)).with("Off", Obj::reference(off))));
        d.set("AP", Obj::Dict(ap));
        if d.get("AS").is_none() {
            d.set("AS", Obj::name("Off"));
        }
        self.put(w.id, Obj::Dict(d));
        Ok(())
    }

    /// The style of a field's font, and the font itself when it can be used
    /// as it is (see `font.rs`).
    pub(crate) fn field_font(&self, da: &Da) -> (StdFont, Option<ExistingFont>) {
        let name = std::str::from_utf8(&da.font).unwrap_or("");
        let dr = self.forms.as_ref().map(|f| &f.dr_fonts);
        let entry = dr.and_then(|dr| dr.get(name)).cloned();
        let font = entry.as_ref().and_then(|f| self.resolve(f));
        let Some(Obj::Dict(fd)) = font else { return (StdFont::of(name).unwrap_or_default(), None) };
        let base = self.val_name(&fd, "BaseFont").map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let desc = match self.val(&fd, "FontDescriptor") {
            Some(Obj::Dict(d)) => Some(d),
            _ => None,
        };
        let mut std = StdFont::of(&base).or_else(|| StdFont::of(name)).unwrap_or_default();
        if let Some(desc) = &desc {
            let fl = self.val_num(desc, "Flags").unwrap_or(0.0) as u32;
            if fl & (1 << 18) != 0 {
                std.bold = true;
            }
            if fl & (1 << 6) != 0 {
                std.italic = true;
            }
            if StdFont::of(&base).is_none() && fl & 2 != 0 {
                std.family = crate::font::Family::Times;
            }
            if StdFont::of(&base).is_none() && fl & 1 != 0 {
                std.family = crate::font::Family::Courier;
            }
        }
        let existing = entry.and_then(|obj| self.existing_font(&fd, desc.as_ref(), obj));
        (std, existing)
    }

    /// A simple font of the form whose codes are known (`/Encoding`
    /// WinAnsi, or `/Differences` on it or on the standard encoding) and
    /// that has `/Widths`.
    fn existing_font(&self, fd: &Dict, desc: Option<&Dict>, obj: Obj) -> Option<ExistingFont> {
        let sub = self.val_name(fd, "Subtype")?;
        if !matches!(sub.as_slice(), b"Type1" | b"TrueType" | b"MMType1") {
            return None;
        }
        let first = self.val_num(fd, "FirstChar")?.max(0.0) as u32;
        let Some(Obj::Array(w)) = self.val(fd, "Widths") else { return None };
        let widths: Vec<f64> = w.iter().map(|x| self.resolve(x).and_then(|x| x.as_f64()).unwrap_or(0.0)).collect();
        let mut map: [Option<char>; 256] = [None; 256];
        let set_win = |map: &mut [Option<char>; 256]| {
            for c in (0x20u32..=0x17f).chain([0x192, 0x2c6, 0x2dc, 0x2013, 0x2014, 0x2018, 0x2019, 0x201a, 0x201c, 0x201d, 0x201e, 0x2020, 0x2021, 0x2022, 0x2026, 0x2030, 0x2039, 0x203a, 0x20ac, 0x2122]) {
                if let Some(ch) = char::from_u32(c) {
                    if let Some(code) = win_ansi(ch) {
                        map[code as usize] = Some(ch);
                    }
                }
            }
        };
        let set_standard = |map: &mut [Option<char>; 256]| {
            for code in 0x20u8..=0x7e {
                map[code as usize] = Some(match code {
                    0x27 => '’',
                    0x60 => '‘',
                    c => c as char,
                });
            }
        };
        match self.val(fd, "Encoding") {
            Some(Obj::Name(n)) if n == b"WinAnsiEncoding" => set_win(&mut map),
            Some(Obj::Dict(e)) => {
                match self.val_name(&e, "BaseEncoding").as_deref() {
                    Some(b"WinAnsiEncoding") => set_win(&mut map),
                    None => set_standard(&mut map),
                    _ => return None,
                }
                if let Some(Obj::Array(diffs)) = self.val(&e, "Differences") {
                    let mut code = 0usize;
                    for d in diffs {
                        match d {
                            Obj::Int(c) => code = c.clamp(0, 255) as usize,
                            Obj::Name(n) => {
                                if code < 256 {
                                    map[code] = glyph_char(&String::from_utf8_lossy(&n));
                                }
                                code += 1;
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => return None,
        }
        let mut codes = std::collections::BTreeMap::new();
        for (code, c) in map.iter().enumerate() {
            if let Some(c) = c {
                codes.entry(*c).or_insert(code as u8);
            }
        }
        let (ascent, descent) = match desc {
            Some(d) => (
                self.val_num(d, "Ascent").filter(|a| *a > 0.0).unwrap_or(718.0),
                self.val_num(d, "Descent").map(f64::abs).filter(|a| *a > 0.0).unwrap_or(207.0),
            ),
            None => (718.0, 207.0),
        };
        Some(ExistingFont { obj, first_char: first, widths, codes, ascent, descent })
    }

    /// Write a new normal appearance for a text or choice widget.
    pub(crate) fn regenerate(&mut self, f: &Field, w: &Widget) -> Result<(), String> {
        let wd = self.get_dict(w.id).ok_or("a widget is missing")?;
        let da_text = obj_str(self.val(&wd, "DA").as_ref()).or_else(|| f.da.clone()).unwrap_or_else(|| "/Helv 0 Tf 0 g".into());
        let mut da = parse_da(&da_text);
        // A recognized format script (`/AA /F`) decides what is shown; the
        // value (`/V`) stays as it is.
        let formatted =
            if matches!(f.kind, FieldKind::Text | FieldKind::Combo) && !f.password() { self.formatted_display(f) } else { None };
        if formatted.as_ref().is_some_and(|x| x.red) {
            da.color = "1 0 0 rg".into();
        }
        let (std, existing) = self.field_font(&da);
        let font_name = if da.font.is_empty() { b"Helv".to_vec() } else { da.font.clone() };
        let mk = match self.val(&wd, "MK") {
            Some(Obj::Dict(m)) => m,
            _ => Dict::new(),
        };
        let quadding = self.val_num(&wd, "Q").map_or(f.quadding, |q| q.clamp(0.0, 2.0) as u8);
        let rot = self.val_num(&mk, "R").unwrap_or(0.0).rem_euclid(360.0) as i32;
        let (rw, rh) = (w.rect[2] - w.rect[0], w.rect[3] - w.rect[1]);
        let (bw_, bh_) = if rot == 90 || rot == 270 { (rh, rw) } else { (rw, rh) };
        let border_w = match self.val(&wd, "BS") {
            Some(Obj::Dict(bs)) => self.val_num(&bs, "W").unwrap_or(1.0),
            _ => 1.0,
        };
        let bg = color_ops(self.val(&mk, "BG").as_ref(), false);
        let bc = color_ops(self.val(&mk, "BC").as_ref(), true);
        let border_w = if bc.is_some() { border_w } else { 0.0 };
        let pad = (border_w * 2.0).max(1.0);
        // What is shown, in drawing order (right-to-left lines reversed).
        let shown = match f.kind {
            _ if formatted.is_some() => formatted.map(|x| x.text).unwrap_or_default(),
            FieldKind::Combo => f.display_of(&f.value),
            _ if f.password() => "*".repeat(f.value.chars().count()),
            _ => f.value.clone(),
        };
        let texts: Vec<String> = match f.kind {
            FieldKind::List => f.options.iter().map(|(_, d)| visual_order(d)).collect(),
            _ => shown.split('\n').map(|l| visual_order(l.trim_end_matches('\r'))).collect(),
        };
        let text_refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let mut enc = Encoder::for_texts(&text_refs, std, existing);
        let (asc, desc) = enc.metrics();
        let (asc, desc) = (asc / 1000.0, desc / 1000.0);
        let mut c = String::from("/Tx BMC\nq\n");
        if let Some(bg) = &bg {
            c.push_str(bg);
            c.push_str("\n0 0 ");
            num(&mut c, bw_);
            c.push(' ');
            num(&mut c, bh_);
            c.push_str(" re f\n");
        }
        if let (Some(bc), true) = (&bc, border_w > 0.0) {
            c.push_str(bc);
            c.push('\n');
            num(&mut c, border_w);
            c.push_str(" w ");
            for v in [border_w * 0.5, border_w * 0.5, bw_ - border_w, bh_ - border_w] {
                num(&mut c, v);
                c.push(' ');
            }
            c.push_str("re S\n");
        }
        // Clip to the inside.
        for v in [pad, pad, (bw_ - 2.0 * pad).max(0.0), (bh_ - 2.0 * pad).max(0.0)] {
            num(&mut c, v);
            c.push(' ');
        }
        c.push_str("re W n\n");
        let inner_w = (bw_ - 2.0 * pad - 4.0).max(1.0);
        let inner_h = (bh_ - 2.0 * pad).max(1.0);
        let font_res = String::from_utf8_lossy(&font_name).into_owned();
        let mut font_ref = Vec::new();
        crate::obj::write_name(&mut font_ref, &font_name);
        let font_op = String::from_utf8_lossy(&font_ref).into_owned();
        let set_font = |c: &mut String, size: f64| {
            c.push_str(&font_op);
            c.push(' ');
            num(c, size);
            c.push_str(" Tf ");
            c.push_str(&da.color);
            c.push('\n');
        };
        match f.kind {
            FieldKind::List => {
                let size = if da.size > 0.0 { da.size } else { 12.0 };
                let line = size * 1.15;
                let mut y = bh_ - pad - line;
                let top = f.top_index.min(f.options.len().saturating_sub(1));
                let selected = |e: &String| f.values.contains(e) || (f.values.is_empty() && *e == f.value);
                for ((export, _), text) in f.options.iter().zip(&texts).skip(top) {
                    if y + line < 0.0 {
                        break;
                    }
                    if selected(export) {
                        c.push_str("0.6 0.75 0.85 rg\n");
                        for v in [pad, y, bw_ - 2.0 * pad, line] {
                            num(&mut c, v);
                            c.push(' ');
                        }
                        c.push_str("re f\n");
                    }
                    let b = enc.encode(text);
                    c.push_str("BT\n");
                    set_font(&mut c, size);
                    let x = pad + 2.0 + align(quadding, inner_w - 2.0, b.width * size / 1000.0);
                    num(&mut c, x);
                    c.push(' ');
                    num(&mut c, y + (line - size * (asc + desc)) * 0.5 + size * desc);
                    c.push_str(" Td\n");
                    enc.show(&mut c, &b);
                    c.push_str("ET\n");
                    y -= line;
                }
            }
            _ if f.multiline() => {
                let size = if da.size > 0.0 { da.size } else { 12.0 };
                let mut lines = Vec::new();
                for para in shown.split('\n') {
                    for l in wrap(&enc, para.trim_end_matches('\r'), size, inner_w) {
                        lines.push(visual_order(&l));
                    }
                }
                let line_h = size * 1.15;
                c.push_str("BT\n");
                set_font(&mut c, size);
                let mut y = bh_ - pad - size * asc - 1.0;
                let (mut last_x, mut last_y) = (0.0, 0.0);
                for l in lines {
                    let l = enc.encode(&l);
                    let wpt = l.width * size / 1000.0;
                    let x = pad + 2.0 + align(quadding, inner_w, wpt);
                    num(&mut c, x - last_x);
                    c.push(' ');
                    num(&mut c, y - last_y);
                    c.push_str(" Td\n");
                    enc.show(&mut c, &l);
                    last_x = x;
                    last_y = y;
                    y -= line_h;
                }
                c.push_str("ET\n");
            }
            _ => {
                let line = texts.first().cloned().unwrap_or_default();
                let comb = f.comb();
                let width_1 = enc.measure(&line) / 1000.0;
                let size = if da.size > 0.0 {
                    da.size
                } else {
                    // Auto: as large as the height allows (at most 12),
                    // smaller if the text is too long.
                    let by_h = (inner_h / (asc + desc + 0.15)).min(12.0);
                    let by_w = if width_1 > 0.0 && !comb { inner_w / width_1 } else { by_h };
                    by_h.min(by_w).max(4.0)
                };
                c.push_str("BT\n");
                set_font(&mut c, size);
                let y = (bh_ - size * (asc + desc)) * 0.5 + size * desc;
                if comb {
                    // MaxLen cells across the width; /Q moves the text to
                    // the middle or the last cells.
                    let n = f.max_len.unwrap_or(1).max(1);
                    let chars: Vec<char> = line.chars().take(n).collect();
                    let first = match quadding {
                        1 => (n - chars.len()) / 2,
                        2 => n - chars.len(),
                        _ => 0,
                    };
                    let cell = bw_ / n as f64;
                    let mut last_x = 0.0;
                    for (i, ch) in chars.iter().enumerate() {
                        let one = enc.encode(&ch.to_string());
                        let cw = one.width * size / 1000.0;
                        let x = cell * (first + i) as f64 + (cell - cw) * 0.5;
                        num(&mut c, x - last_x);
                        c.push(' ');
                        num(&mut c, if i == 0 { y } else { 0.0 });
                        c.push_str(" Td\n");
                        enc.show(&mut c, &one);
                        last_x = x;
                    }
                } else {
                    let encoded = enc.encode(&line);
                    let x = pad + 2.0 + align(quadding, inner_w, encoded.width * size / 1000.0);
                    num(&mut c, x);
                    c.push(' ');
                    num(&mut c, y);
                    c.push_str(" Td\n");
                    enc.show(&mut c, &encoded);
                }
                c.push_str("ET\n");
            }
        }
        c.push_str("Q\nEMC\n");
        // An appearance made earlier in this session is replaced in place
        // (typing into a field again leaves no old objects behind: the
        // fonts it had made go too).
        let mut ap_dict = match self.val(&wd, "AP") {
            Some(Obj::Dict(ap)) => ap,
            _ => Dict::new(),
        };
        let own = ap_dict.get("N").and_then(Obj::as_ref_id).filter(|id| self.is_new(*id));
        if let Some(id) = own {
            self.drop_new_tree(id, Some(id));
        }
        let font_obj = {
            let quiet = self.quiet;
            let mut add = |o: Obj| {
                let id = if quiet { self.add_quiet(o) } else { self.add(o) };
                id
            };
            enc.resource(&mut add)
        };
        let resources = Dict::new().with("Font", Obj::Dict(Dict::new().with(&font_res, font_obj)));
        let matrix = match rot {
            90 => Some(pdfrust_core::kurbo::Affine::new([0.0, 1.0, -1.0, 0.0, 0.0, 0.0])),
            180 => Some(pdfrust_core::kurbo::Affine::new([-1.0, 0.0, 0.0, -1.0, 0.0, 0.0])),
            270 => Some(pdfrust_core::kurbo::Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, 0.0])),
            _ => None,
        };
        let ap_obj = form_xobject(Rect::new(0.0, 0.0, bw_, bh_), matrix, resources, c);
        let ap = match own {
            Some(id) => {
                self.put(id, ap_obj);
                id
            }
            None => self.add(ap_obj),
        };
        // Only the normal appearance changes: rollover and down
        // appearances (/R, /D) stay.
        ap_dict.set("N", Obj::reference(ap));
        let mut wd = self.get_dict(w.id).ok_or("a widget is missing")?;
        wd.set("AP", Obj::Dict(ap_dict));
        self.put(w.id, Obj::Dict(wd));
        Ok(())
    }

    // ------------------------------------------------------ NeedAppearances

    /// Whether the form asks readers to make the fields' appearances
    /// (`/NeedAppearances true`): then call
    /// [`EditSession::generate_appearances`] after opening.
    pub fn needs_appearances(&self) -> bool {
        match &self.forms {
            Some(f) => f.need_appearances,
            None => self.acro_form().is_some_and(|(_, _, af)| matches!(self.val(&af, "NeedAppearances"), Some(Obj::Bool(true)))),
        }
    }

    /// Make appearances: with `/NeedAppearances`, for every text and choice
    /// widget (the file's may be stale) and for check boxes and radio
    /// buttons that have none; else only for widgets without one. Not a
    /// change of the user's (the document does not become dirty); the
    /// pages are drawn again after the next `apply`. Once every widget has
    /// an appearance, a save also clears `/NeedAppearances`. Returns the
    /// number of widgets given an appearance.
    pub fn generate_appearances(&mut self) -> usize {
        let all = self.needs_appearances();
        let fields = self.forms().fields.clone();
        let was = self.quiet;
        self.quiet = true;
        let mut n = 0;
        for (fi, f) in fields.iter().enumerate() {
            for w in &f.widgets {
                let ok = match f.kind {
                    FieldKind::Text | FieldKind::Combo | FieldKind::List if all || !w.has_appearance => self.regenerate(f, w).is_ok(),
                    FieldKind::CheckBox | FieldKind::Radio if !w.has_appearance => self.make_check_appearance(w).is_ok(),
                    FieldKind::PushButton if !w.has_appearance => self.make_push_appearance(f.da.as_deref(), w).is_ok(),
                    _ => false,
                };
                if ok {
                    n += 1;
                    if let Some(p) = w.page {
                        self.touch(p);
                    }
                }
            }
            if let Some(forms) = &mut self.forms {
                for (wi, w) in forms.fields[fi].widgets.iter_mut().enumerate() {
                    if !w.has_appearance && matches!(f.kind, FieldKind::CheckBox | FieldKind::Radio) && f.widgets[wi].on_state.is_none() {
                        w.on_state = Some(b"Yes".to_vec());
                    }
                    if f.kind != FieldKind::Signature {
                        w.has_appearance = true;
                    }
                }
            }
        }
        self.quiet = was;
        n
    }

    /// The form dictionary (or the catalog holding it) without
    /// `/NeedAppearances`, when the flag is set and every widget has an
    /// appearance now; for the update.
    pub(crate) fn need_appearances_cleared(&self) -> Option<(Id, Obj)> {
        let (id, indirect, mut af) = self.acro_form()?;
        if !matches!(self.val(&af, "NeedAppearances"), Some(Obj::Bool(true))) {
            return None;
        }
        let forms;
        let fields = match &self.forms {
            Some(f) => &f.fields,
            None => {
                forms = self.read_forms();
                &forms.fields
            }
        };
        // As the widgets are now (appearances written this session count).
        let complete = fields.iter().flat_map(|f| &f.widgets).all(|w| {
            self.get_dict(w.id).is_some_and(|d| self.has_normal_appearance(&d))
        });
        if !complete {
            return None;
        }
        af.remove("NeedAppearances");
        if indirect {
            return Some((id, Obj::Dict(af)));
        }
        let mut catalog = self.get_dict(id)?;
        catalog.set("AcroForm", Obj::Dict(af));
        Some((id, Obj::Dict(catalog)))
    }
}

pub(crate) fn align(q: u8, avail: f64, w: f64) -> f64 {
    match q {
        1 => ((avail - w) * 0.5).max(0.0),
        2 => (avail - w).max(0.0),
        _ => 0.0,
    }
}

/// Break `text` into lines no wider than `width` points (at line breaks in
/// the text and between words; a word wider than a line is cut).
pub(crate) fn wrap(enc: &Encoder, text: &str, size: f64, width: f64) -> Vec<String> {
    let mut lines = Vec::new();
    let max = width * 1000.0 / size.max(0.1);
    for para in text.split('\n') {
        let para = para.trim_end_matches('\r');
        let mut line = String::new();
        for word in para.split(' ') {
            let candidate = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if enc.measure(&candidate) <= max {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            // Cut a word that does not fit on a line of its own.
            let mut piece = String::new();
            for ch in word.chars() {
                piece.push(ch);
                if enc.measure(&piece) > max && piece.chars().count() > 1 {
                    piece.pop();
                    lines.push(std::mem::take(&mut piece));
                    piece.push(ch);
                }
            }
            line = piece;
        }
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_default_appearance() {
        assert_eq!(parse_da("/Helv 12 Tf 0 g"), Da { font: b"Helv".to_vec(), size: 12.0, color: "0 g".into() });
        assert_eq!(parse_da("0 0 1 rg /TiRo 0 Tf"), Da { font: b"TiRo".to_vec(), size: 0.0, color: "0 0 1 rg".into() });
        assert_eq!(parse_da("").font, b"Helv".to_vec());
    }

    #[test]
    fn reads_default_appearance_without_spaces_and_with_escapes() {
        assert_eq!(parse_da("0 g/Helv 10 Tf"), Da { font: b"Helv".to_vec(), size: 10.0, color: "0 g".into() });
        assert_eq!(parse_da("/Arial#20Bold 9 Tf 1 0 0 rg"), Da { font: b"Arial Bold".to_vec(), size: 9.0, color: "1 0 0 rg".into() });
        assert_eq!(parse_da("/F1 8 Tf/F2 11 Tf 0.5 g").font, b"F2".to_vec(), "the last Tf counts");
        assert_eq!(parse_da("/Helv 0 Tf 0 0 0 1 k").color, "0 0 0 1 k");
        assert_eq!(parse_da("/Cour 7.5 Tf .2 g").size, 7.5);
        assert_eq!(parse_da("(x) Tj /Helv 6 Tf").size, 6.0, "a string before does not confuse it");
    }

    #[test]
    fn wraps_words() {
        let e = Encoder::standard(StdFont::default());
        let lines = wrap(&e, "aaa bbb ccc\nd", 10.0, 45.0);
        assert_eq!(lines, vec!["aaa bbb", "ccc", "d"]);
        let long = wrap(&e, "abcdefghijkl", 10.0, 20.0);
        assert!(long.len() > 2 && long.iter().all(|l| e.measure(l) * 0.01 <= 20.0));
    }
}
