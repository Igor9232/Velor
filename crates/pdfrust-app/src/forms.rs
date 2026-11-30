//! Interactive forms beyond typing into a field: the state of the form
//! features of a tab (highlights, notices, dialogs, the XFA answer, the
//! form designer) and the pure decisions behind them (data formats, import
//! reports, flatten options, designer geometry and names, field specs).
//! The application side is `forms_app.rs`, the egui side `forms_ui.rs`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use pdfrust_annot::actions::{SubmitFormat, SubmitRequest};
use pdfrust_annot::designer::{NewField, NewFieldKind};
use pdfrust_annot::flatten::{FlattenOptions, FlattenReport};
use pdfrust_annot::{field_flags, EditSession, Field, FieldKind, ImportReport, XfaKind, XfaSaveMode};
use pdfrust_core::kurbo::{Point, Rect};

use crate::l10n::Text as _;

// ------------------------------------------------------------- data files

/// A form data file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataFormat {
    Fdf,
    Xfdf,
    Csv,
}

impl DataFormat {
    pub fn ext(self) -> &'static str {
        match self {
            DataFormat::Fdf => "fdf",
            DataFormat::Xfdf => "xfdf",
            DataFormat::Csv => "csv",
        }
    }

    /// The format of a data file, from its content (not its name).
    pub fn detect(bytes: &[u8]) -> Option<DataFormat> {
        let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let start = b.iter().position(|c| !c.is_ascii_whitespace()).unwrap_or(b.len());
        let b = &b[start..];
        if b.starts_with(b"%FDF") {
            return Some(DataFormat::Fdf);
        }
        if b.starts_with(b"<") {
            let head = &b[..b.len().min(4096)];
            let head = String::from_utf8_lossy(head).to_ascii_lowercase();
            return head.contains("<xfdf").then_some(DataFormat::Xfdf);
        }
        if b.starts_with(b"%PDF") || b.is_empty() {
            return None;
        }
        // Text with a delimiter in its first line: CSV / TSV.
        let text = std::str::from_utf8(b).ok()?;
        let first = text.lines().next().unwrap_or("");
        (first.contains(',') || first.contains(';') || first.contains('\t') || !first.trim().is_empty()).then_some(DataFormat::Csv)
    }
}

/// The lines of an import's report, in the interface language.
pub fn import_report_lines(r: &ImportReport) -> Vec<String> {
    let mut out = Vec::new();
    if r.fields_set > 0 || r.fields_unchanged > 0 {
        out.push(T::ReportFieldsSet.fill(&[&r.fields_set, &r.fields_unchanged]));
    }
    if r.annotations_added > 0 || r.annotations_replaced > 0 {
        out.push(T::ReportAnnots.fill(&[&r.annotations_added, &r.annotations_replaced]));
    }
    if !r.unknown_fields.is_empty() {
        out.push(T::ReportUnknown.fill(&[&list(&r.unknown_fields)]));
    }
    for (field, why) in &r.rejected {
        out.push(T::ReportRejected.fill(&[field, &crate::edit::text::annot_message(why)]));
    }
    for why in &r.annotations_skipped {
        out.push(T::ReportSkipped.fill(&[why]));
    }
    if out.is_empty() {
        out.push(T::ReportNothing.get().to_owned());
    }
    out
}

/// What flattening did, in words.
pub fn flatten_report_lines(r: &FlattenReport) -> Vec<String> {
    let mut out = vec![T::FlattenDone.fill(&[&r.flattened, &pdfrust_edit::describe_pages(&r.pages)])];
    if r.removed_unprinted > 0 {
        out.push(T::FlattenUnprinted.fill(&[&r.removed_unprinted]));
    }
    if !r.kept.is_empty() {
        out.push(T::FlattenKept.fill(&[&r.kept.len()]));
    }
    if r.form_removed {
        out.push(T::FlattenFormGone.get().to_owned());
    }
    out
}

/// Names, a few of them.
fn list(names: &[String]) -> String {
    let mut s: Vec<&str> = names.iter().take(8).map(String::as_str).collect();
    if names.len() > 8 {
        s.push("…");
    }
    s.join(", ")
}

// ------------------------------------------------------------- the dialogs

/// What to flatten (the Flatten dialog).
#[derive(Debug, Clone, PartialEq)]
pub struct FlattenDialog {
    /// 0 form fields, 1 annotations, 2 both.
    pub what: u8,
    pub all_pages: bool,
    pub range: String,
    pub all_types: bool,
    /// Annotation subtypes offered, with their choice.
    pub types: Vec<(&'static str, bool)>,
    pub error: Option<String>,
}

/// The annotation types the Flatten dialog offers.
pub const FLATTEN_TYPES: [&str; 13] =
    ["Highlight", "Underline", "StrikeOut", "Squiggly", "Text", "FreeText", "Ink", "Line", "Square", "Circle", "Polygon", "Stamp", "Caret"];

impl Default for FlattenDialog {
    fn default() -> Self {
        FlattenDialog {
            what: 2,
            all_pages: true,
            range: String::new(),
            all_types: true,
            types: FLATTEN_TYPES.iter().map(|t| (*t, true)).collect(),
            error: None,
        }
    }
}

impl FlattenDialog {
    /// The options asked for, for a document of `count` pages.
    pub fn options(&self, count: usize) -> Result<FlattenOptions, String> {
        let pages = if self.all_pages {
            None
        } else {
            let p = pdfrust_edit::parse_pages(&crate::pagetools::text::pages_input(&self.range), count)
                .map_err(|e| crate::pagetools::text::range_error(&e))?;
            let mut p = p;
            p.sort_unstable();
            p.dedup();
            Some(p)
        };
        let subtypes = if self.what == 0 || self.all_types {
            None
        } else {
            let t: Vec<String> = self.types.iter().filter(|t| t.1).map(|t| t.0.to_owned()).collect();
            if t.is_empty() {
                return Err(T::FlattenNoTypes.get().into());
            }
            Some(t)
        };
        Ok(FlattenOptions { fields: self.what != 1, annotations: self.what != 0, pages, subtypes, ..Default::default() })
    }
}

/// A dialog of the form features (one at a time).
#[derive(Debug, Clone, PartialEq)]
pub enum FormDialog {
    /// What an import, a flatten ... did.
    Report { title: String, lines: Vec<String> },
    Flatten(FlattenDialog),
    /// "Reset the form?" before a push button's reset (or the menu's).
    Reset { button: Option<(usize, usize)> },
    /// A SubmitForm action: shown, never sent; its data can be saved.
    Submit(SubmitRequest),
    /// An ImportData action: the file it names; the user chooses one.
    ImportData { file: String },
    /// Before the first save of a static XFA form.
    Xfa,
    /// Which of the form's rows to import (a CSV with several rows).
    CsvRow { data: Arc<Vec<u8>>, rows: usize, row: usize },
}

/// Commands of the form features (from the menu, the dialogs, the
/// designer's strip).
#[derive(Debug, Clone, PartialEq)]
pub enum FormCmd {
    ToggleHighlight,
    ToggleRequired,
    DismissScripts,
    DismissNotice,
    Export(DataFormat),
    Import,
    ExportComments(DataFormat),
    ImportComments,
    OpenFlatten,
    Flatten,
    OpenReset,
    /// The answer to "Reset the form?".
    Reset(bool),
    CloseDialog,
    /// Save a SubmitForm action's data to a file.
    SubmitSave,
    /// Choose a file for an ImportData action.
    ImportDataChoose,
    /// What to do with the XFA data (`None`: cancel the save).
    Xfa(Option<XfaSaveMode>),
    /// A file-select field (field index): choose the file name.
    BrowseFile(usize),
    /// Import row `n` of the CSV of `FormDialog::CsvRow`.
    CsvRow(usize),
    /// "Calculate fields automatically" on or off.
    ToggleCalculations,
    /// The separator of exported CSV data.
    CsvDelimiter(char),
    // The designer.
    ToggleDesign,
    DesignTool(DesignTool),
    DesignDelete,
    DesignDuplicate,
    DesignCopyToPages,
    DesignApply,
    DesignTabDone,
    DesignTabClear,
    DesignOrder { rows: bool },
    /// Line up the selected widgets.
    DesignAlign(Align),
}

// ------------------------------------------------------------- the state

/// A widget as the overlays show it.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldBox {
    pub field: usize,
    pub widget: usize,
    pub page: usize,
    /// Page space.
    pub rect: Rect,
    pub kind: FieldKind,
    pub name: String,
    /// It can be filled in (not read-only, not hidden).
    pub fillable: bool,
    /// Required and empty.
    pub required_empty: bool,
    pub hidden: bool,
}

/// Every widget of the session's form.
pub fn field_boxes(s: &mut EditSession) -> Vec<FieldBox> {
    let unfilled = s.unfilled_required();
    let geo: Vec<_> = (0..s.page_count()).filter_map(|p| s.page(p).copied()).collect();
    let forms = s.forms();
    let mut out = Vec::new();
    for (fi, f) in forms.fields.iter().enumerate() {
        for (wi, w) in f.widgets.iter().enumerate() {
            let Some(page) = w.page else { continue };
            let Some(g) = geo.get(page) else { continue };
            out.push(FieldBox {
                field: fi,
                widget: wi,
                page,
                rect: g.user_rect_to_page(w.rect),
                kind: f.kind,
                name: f.name.clone(),
                fillable: f.editable() && !w.hidden,
                required_empty: unfilled.contains(&fi),
                hidden: w.hidden,
            });
        }
    }
    out
}

/// The form features of one tab.
#[derive(Debug, Default)]
pub struct FormState {
    /// Tint every fillable field.
    pub highlight: bool,
    /// Outline the required fields that are empty.
    pub required: bool,
    /// The widgets for the overlays (made again after each change).
    pub boxes: Option<Arc<Vec<FieldBox>>>,
    /// The scripts the form has that are not run were looked up.
    pub scripts_checked: bool,
    /// "This form uses scripts Velor does not run": the fields.
    pub scripts_notice: Option<Vec<String>>,
    /// A notice over the page (not blocking): required fields before
    /// saving or printing, and the like.
    pub notice: Option<String>,
    /// XFA, once looked up.
    pub xfa: Option<XfaKind>,
    /// What to do with a static XFA form's data, as answered.
    pub xfa_answer: Option<XfaSaveMode>,
    /// A save waiting for the XFA answer (its target; `None`: the file).
    pub xfa_save: Option<Option<PathBuf>>,
    /// The answers per file (kept while Velor runs).
    pub xfa_memory: HashMap<PathBuf, XfaSaveMode>,
    pub dialog: Option<FormDialog>,
    pub design: Option<Designer>,
    /// The field "Go to field" showed: page, rectangle (page space), until
    /// when it is outlined.
    pub flash: Option<(usize, Rect, std::time::Instant)>,
    /// The separator of exported CSV data, as chosen (`None`: the
    /// interface language's, [`default_csv_delimiter`]).
    pub csv: Option<char>,
    /// Bumped on every change shown (part of the interface's key).
    pub gen: u64,
}

/// How long "Go to field" outlines the field.
pub const FLASH: std::time::Duration = std::time::Duration::from_millis(1600);

/// Where the view's top left goes to show the field `r` (page space, y
/// down): `margin` above and left of it, not before the page's corner.
pub fn goto_point(r: Rect, margin: f64) -> Point {
    Point::new((r.x0 - margin).max(0.0), (r.y0 - margin).max(0.0))
}

/// `prelude` with calculations `on` (on is the session's default: no op).
pub fn with_calculations(mut prelude: Vec<crate::edit::Op>, on: bool) -> Vec<crate::edit::Op> {
    prelude.retain(|o| !matches!(o, crate::edit::Op::Calculations(_)));
    if !on {
        prelude.push(crate::edit::Op::Calculations(false));
    }
    prelude
}

/// The separators offered for exported CSV data.
pub const CSV_DELIMITERS: [char; 3] = [',', ';', '\u{9}'];

/// The CSV separator a spreadsheet of `lang` expects: Croatian Excel (and
/// that of every locale with a decimal comma) splits on semicolons.
pub fn default_csv_delimiter(lang: crate::l10n::Lang) -> char {
    match lang {
        crate::l10n::Lang::Hr => ';',
        _ => ',',
    }
}

impl FormState {
    /// The state for the next document of the tab: the toggles and the
    /// remembered XFA answers stay.
    pub fn next(&mut self) -> FormState {
        FormState { highlight: self.highlight, required: self.required, xfa_memory: std::mem::take(&mut self.xfa_memory), csv: self.csv, ..Default::default() }
    }

    /// The separator of exported CSV data.
    pub fn csv_delimiter(&self) -> char {
        self.csv.unwrap_or_else(|| default_csv_delimiter(crate::l10n::lang()))
    }

    pub fn touch(&mut self) {
        self.gen = self.gen.wrapping_add(1);
    }

    /// Whether anything of the forms is drawn over the pages.
    pub fn overlays(&self) -> bool {
        self.highlight || self.required || self.design.is_some()
    }

    /// Whether egui shows anything of the forms.
    pub fn active(&self) -> bool {
        self.dialog.is_some() || self.design.is_some() || self.notice.is_some() || self.scripts_notice.is_some()
    }

    /// Filling in is off: a dynamic XFA form.
    pub fn fill_off(&self) -> bool {
        self.xfa == Some(XfaKind::Dynamic)
    }
}

// ------------------------------------------------------------- designer

/// A tool of the form designer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DesignTool {
    #[default]
    Select,
    Text,
    Multiline,
    CheckBox,
    Radio,
    Combo,
    List,
    Button,
    Signature,
    /// Click the fields in the order Tab should take.
    TabOrder,
}

impl DesignTool {
    pub const ALL: [DesignTool; 10] = [
        DesignTool::Select,
        DesignTool::Text,
        DesignTool::Multiline,
        DesignTool::CheckBox,
        DesignTool::Radio,
        DesignTool::Combo,
        DesignTool::List,
        DesignTool::Button,
        DesignTool::Signature,
        DesignTool::TabOrder,
    ];

    /// It makes a field.
    pub fn creates(self) -> bool {
        !matches!(self, DesignTool::Select | DesignTool::TabOrder)
    }

    pub fn name(self) -> &'static str {
        match self {
            DesignTool::Select => T::DSelect.get(),
            DesignTool::Text => T::DText.get(),
            DesignTool::Multiline => T::DMultiline.get(),
            DesignTool::CheckBox => T::DCheckBox.get(),
            DesignTool::Radio => T::DRadio.get(),
            DesignTool::Combo => T::DCombo.get(),
            DesignTool::List => T::DList.get(),
            DesignTool::Button => T::DButton.get(),
            DesignTool::Signature => T::DSignature.get(),
            DesignTool::TabOrder => T::DTabOrder.get(),
        }
    }

    /// The size of a field made by a click (page space points).
    pub fn default_size(self) -> (f64, f64) {
        match self {
            DesignTool::CheckBox | DesignTool::Radio => (14.0, 14.0),
            DesignTool::Multiline => (200.0, 60.0),
            DesignTool::List => (150.0, 60.0),
            DesignTool::Button => (90.0, 24.0),
            DesignTool::Signature => (180.0, 50.0),
            _ => (150.0, 22.0),
        }
    }

    /// The first part of the names of new fields.
    fn base_name(self) -> &'static str {
        match self {
            DesignTool::Text | DesignTool::Multiline => "Text",
            DesignTool::CheckBox => "CheckBox",
            DesignTool::Radio => "Group",
            DesignTool::Combo => "Dropdown",
            DesignTool::List => "List",
            DesignTool::Button => "Button",
            DesignTool::Signature => "Signature",
            _ => "Field",
        }
    }
}

/// A drag of the designer (page space points).
#[derive(Debug, Clone, PartialEq)]
pub enum DesignDrag {
    Create { page: usize, from: Point, to: Point },
    Move { page: usize, field: usize, widget: usize, start: Rect, from: Point, to: Point },
    Resize { page: usize, field: usize, widget: usize, start: Rect, handle: u8, to: Point },
    /// A rubber band selecting the widgets it touches (`add`: Shift, to
    /// the selection).
    Marquee { page: usize, from: Point, to: Point, add: bool },
    /// The selected widgets of a page moved together.
    Group { page: usize, start: Vec<((usize, usize), Rect)>, from: Point, to: Point },
}

impl DesignDrag {
    pub fn page(&self) -> usize {
        match self {
            DesignDrag::Create { page, .. }
            | DesignDrag::Move { page, .. }
            | DesignDrag::Resize { page, .. }
            | DesignDrag::Marquee { page, .. }
            | DesignDrag::Group { page, .. } => *page,
        }
    }

    /// The pointer moved to `p`.
    pub fn set_to(&mut self, p: Point) {
        match self {
            DesignDrag::Create { to, .. }
            | DesignDrag::Move { to, .. }
            | DesignDrag::Resize { to, .. }
            | DesignDrag::Marquee { to, .. }
            | DesignDrag::Group { to, .. } => *to = p,
        }
    }
}

/// How the selected widgets are lined up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
    Top,
    Bottom,
    /// Their centres on one vertical line.
    CentreH,
    /// Their centres on one horizontal line.
    CentreV,
    /// The same gaps between them, left to right.
    DistributeH,
    /// The same gaps between them, top to bottom.
    DistributeV,
}

impl Align {
    pub const ALL: [Align; 8] =
        [Align::Left, Align::CentreH, Align::Right, Align::Top, Align::CentreV, Align::Bottom, Align::DistributeH, Align::DistributeV];

    pub fn name(self) -> &'static str {
        match self {
            Align::Left => T::DAlignLeft.get(),
            Align::Right => T::DAlignRight.get(),
            Align::Top => T::DAlignTop.get(),
            Align::Bottom => T::DAlignBottom.get(),
            Align::CentreH => T::DAlignCentreH.get(),
            Align::CentreV => T::DAlignCentreV.get(),
            Align::DistributeH => T::DDistributeH.get(),
            Align::DistributeV => T::DDistributeV.get(),
        }
    }

    /// Distributing needs three widgets; lining up two.
    pub fn needs(self) -> usize {
        if matches!(self, Align::DistributeH | Align::DistributeV) { 3 } else { 2 }
    }
}

/// `rects` (page space, y down) lined up as `a` says: to the first one's
/// edge (or centre), or spread evenly between the outermost two.
pub fn align(rects: &[Rect], a: Align) -> Vec<Rect> {
    let Some(&first) = rects.first() else { return Vec::new() };
    let mv = |r: Rect, dx: f64, dy: f64| Rect::new(r.x0 + dx, r.y0 + dy, r.x1 + dx, r.y1 + dy);
    match a {
        Align::Left => rects.iter().map(|&r| mv(r, first.x0 - r.x0, 0.0)).collect(),
        Align::Right => rects.iter().map(|&r| mv(r, first.x1 - r.x1, 0.0)).collect(),
        Align::Top => rects.iter().map(|&r| mv(r, 0.0, first.y0 - r.y0)).collect(),
        Align::Bottom => rects.iter().map(|&r| mv(r, 0.0, first.y1 - r.y1)).collect(),
        Align::CentreH => rects.iter().map(|&r| mv(r, first.center().x - r.center().x, 0.0)).collect(),
        Align::CentreV => rects.iter().map(|&r| mv(r, 0.0, first.center().y - r.center().y)).collect(),
        Align::DistributeH | Align::DistributeV => {
            let horizontal = a == Align::DistributeH;
            // (start, length) along the axis.
            let lo = |r: &Rect| -> (f64, f64) { if horizontal { (r.x0, r.width()) } else { (r.y0, r.height()) } };
            let mut order: Vec<usize> = (0..rects.len()).collect();
            order.sort_by(|&i, &j| lo(&rects[i]).0.total_cmp(&lo(&rects[j]).0));
            let mut out = rects.to_vec();
            if rects.len() < 3 {
                return out;
            }
            let (start, _) = lo(&rects[order[0]]);
            let last = &rects[*order.last().expect("three")];
            let end = lo(last).0 + lo(last).1;
            let total: f64 = rects.iter().map(|r| lo(r).1).sum();
            let gap = (end - start - total) / (rects.len() - 1) as f64;
            let mut at = start;
            for &i in &order {
                let (x, w) = lo(&rects[i]);
                out[i] = if horizontal { mv(rects[i], at - x, 0.0) } else { mv(rects[i], 0.0, at - x) };
                at += w + gap;
            }
            out
        }
    }
}

/// The widgets (field, widget) of `page` that the rubber band `r` touches.
pub fn marquee_pick(boxes: &[FieldBox], page: usize, r: Rect) -> Vec<(usize, usize)> {
    boxes.iter().filter(|b| b.page == page && b.rect.intersect(r).area() > 0.0).map(|b| (b.field, b.widget)).collect()
}

/// The nudge that makes `moving` (page space) meet an edge or centre of
/// one of `others` within `tol`, on each axis (zero where none is near).
pub fn snap_offset(moving: Rect, others: &[Rect], tol: f64) -> pdfrust_core::kurbo::Vec2 {
    let best = |mine: [f64; 3], theirs: &mut dyn Iterator<Item = [f64; 3]>| -> f64 {
        let mut best: Option<f64> = None;
        for t in theirs {
            for m in mine {
                for v in t {
                    let d = v - m;
                    if d.abs() <= tol && best.is_none_or(|b| d.abs() < b.abs()) {
                        best = Some(d);
                    }
                }
            }
        }
        best.unwrap_or(0.0)
    };
    let xs = |r: &Rect| [r.x0, r.center().x, r.x1];
    let ys = |r: &Rect| [r.y0, r.center().y, r.y1];
    pdfrust_core::kurbo::Vec2::new(best(xs(&moving), &mut others.iter().map(xs)), best(ys(&moving), &mut others.iter().map(ys)))
}

/// The properties of the selected field as edited in the popover.
#[derive(Debug, Clone, PartialEq)]
pub struct PropsEdit {
    pub field: usize,
    pub widget: usize,
    pub kind: FieldKind,
    /// The last part of the name (what can be renamed).
    pub name: String,
    pub original_name: String,
    pub tooltip: String,
    pub default: String,
    /// One option per line (`export|shown`, or one text for both).
    pub options: String,
    pub font_size: f32,
    pub align: u8,
    pub required: bool,
    pub read_only: bool,
    pub multiline: bool,
    pub password: bool,
    pub border: bool,
    pub border_color: [f32; 3],
    pub background: bool,
    pub background_color: [f32; 3],
    pub caption: String,
    /// Pages to copy the widget to ("Copy to pages").
    pub pages: String,
    pub error: Option<String>,
}

impl PropsEdit {
    pub fn of(field: usize, widget: usize, f: &Field) -> PropsEdit {
        let da = pdfrust_annot::parse_da(f.da.as_deref().unwrap_or("/Helv 0 Tf 0 g"));
        PropsEdit {
            field,
            widget,
            kind: f.kind,
            name: f.name.rsplit('.').next().unwrap_or(&f.name).to_owned(),
            original_name: f.name.clone(),
            tooltip: f.tooltip.clone().unwrap_or_default(),
            default: f.default_values.first().cloned().unwrap_or_default(),
            options: options_text(&f.options),
            font_size: da.size as f32,
            align: f.quadding.min(2),
            required: f.flags & field_flags::REQUIRED != 0,
            read_only: f.read_only(),
            multiline: f.multiline(),
            password: f.password(),
            border: true,
            border_color: [0.0; 3],
            background: false,
            background_color: [1.0; 3],
            caption: String::new(),
            pages: String::new(),
            error: None,
        }
    }

    /// What changed from `was` (the field as it is), for the field's
    /// in-place edit (`EditSession::edit_field`: its scripts, actions,
    /// widgets and tab order stay). Unchanged properties are left out.
    pub fn field_edit(&self, was: &PropsEdit) -> pdfrust_annot::designer::FieldEdit {
        let mut e = pdfrust_annot::designer::FieldEdit::default();
        let text = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
        if self.tooltip.trim() != was.tooltip.trim() {
            e.tooltip = Some(text(&self.tooltip));
        }
        if self.default != was.default {
            e.default_value = Some((!self.default.is_empty()).then(|| self.default.clone()));
        }
        if matches!(self.kind, FieldKind::Combo | FieldKind::List) && parse_options(&self.options) != parse_options(&was.options) {
            e.options = Some(parse_options(&self.options));
        }
        if self.font_size != was.font_size {
            e.font_size = Some(self.font_size.max(0.0) as f64);
        }
        if self.align != was.align {
            e.align = Some(self.align.min(2));
        }
        if self.required != was.required {
            e.required = Some(self.required);
        }
        if self.read_only != was.read_only {
            e.read_only = Some(self.read_only);
        }
        if self.kind == FieldKind::Text && self.multiline != was.multiline {
            e.multiline = Some(self.multiline);
        }
        if self.kind == FieldKind::Text && self.password != was.password {
            e.password = Some(self.password);
        }
        if (self.border, self.border_color) != (was.border, was.border_color) {
            e.border_color = Some(self.border.then_some(self.border_color));
        }
        if (self.background, self.background_color) != (was.background, was.background_color) {
            e.background = Some(self.background.then_some(self.background_color));
        }
        if self.kind == FieldKind::PushButton && self.caption != was.caption {
            e.caption = Some(self.caption.clone());
        }
        e
    }
}

/// Options as the popover edits them: one per line.
pub fn options_text(options: &[(String, String)]) -> String {
    options.iter().map(|(e, d)| if e == d { e.clone() } else { format!("{e}|{d}") }).collect::<Vec<_>>().join("\n")
}

/// The options of the popover's text: `export|shown`, or one text for both;
/// empty lines skipped.
pub fn parse_options(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| match l.split_once('|') {
            Some((e, d)) => (e.trim().to_owned(), d.trim().to_owned()),
            None => (l.to_owned(), l.to_owned()),
        })
        .collect()
}

/// The form designer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Designer {
    pub tool: DesignTool,
    /// The selected widget (field, widget).
    pub selected: Option<(usize, usize)>,
    /// More selected widgets (Shift+click, a rubber band), besides
    /// `selected`: moved, deleted and lined up together.
    pub also: Vec<(usize, usize)>,
    pub drag: Option<DesignDrag>,
    pub props: Option<PropsEdit>,
    /// The radio group buttons are added to (made with the first).
    pub radio_group: Option<String>,
    /// "Set tab order": the widgets clicked, in order (one page).
    pub tab: Vec<(usize, usize)>,
    pub tab_page: Option<usize>,
}

impl Designer {
    /// Every selected widget, `selected` first.
    pub fn selection(&self) -> Vec<(usize, usize)> {
        self.selected.into_iter().chain(self.also.iter().copied().filter(|w| Some(*w) != self.selected)).collect()
    }

    pub fn is_selected(&self, w: (usize, usize)) -> bool {
        self.selected == Some(w) || self.also.contains(&w)
    }

    /// Shift+click on `w`: in or out of the selection.
    pub fn toggle(&mut self, w: (usize, usize)) {
        if self.selected == Some(w) {
            self.selected = self.also.first().copied();
            if !self.also.is_empty() {
                self.also.remove(0);
            }
        } else if let Some(i) = self.also.iter().position(|x| *x == w) {
            self.also.remove(i);
        } else if self.selected.is_none() {
            self.selected = Some(w);
        } else {
            self.also.push(w);
        }
    }

    /// `ws` selected (`add`: besides what is).
    pub fn select_all_of(&mut self, ws: Vec<(usize, usize)>, add: bool) {
        if !add {
            self.selected = None;
            self.also.clear();
        }
        for w in ws {
            if !self.is_selected(w) {
                if self.selected.is_none() {
                    self.selected = Some(w);
                } else {
                    self.also.push(w);
                }
            }
        }
    }

    /// More than one widget is selected.
    pub fn several(&self) -> bool {
        self.selection().len() > 1
    }
}

/// A new name `base` + number that none of `taken` has.
pub fn new_name(taken: &[String], base: &str) -> String {
    (1..).map(|n| format!("{base}{n}")).find(|n| !taken.iter().any(|t| t == n || t.starts_with(&format!("{n}.")))).unwrap_or_default()
}

/// The spec of a field made with `tool` in `user_rect` of `page`.
pub fn new_field(tool: DesignTool, taken: &[String], radio_group: Option<&str>, radio_count: usize, page: usize, user_rect: [f64; 4]) -> NewField {
    let name = match (tool, radio_group) {
        (DesignTool::Radio, Some(g)) => g.to_owned(),
        _ => new_name(taken, tool.base_name()),
    };
    let opts = || (1..=3).map(|i| T::DefaultOption.fill(&[&i])).map(|o| (o.clone(), o)).collect::<Vec<_>>();
    let kind = match tool {
        DesignTool::Multiline => NewFieldKind::Text { multiline: true, password: false, comb: false, max_len: None, file_select: false },
        DesignTool::CheckBox => NewFieldKind::CheckBox { export: "Yes".into() },
        DesignTool::Radio => NewFieldKind::Radio { export: format!("Choice{}", radio_count + 1) },
        DesignTool::Combo => NewFieldKind::Combo { options: opts(), editable: false },
        DesignTool::List => NewFieldKind::List { options: opts(), multi_select: false },
        DesignTool::Button => NewFieldKind::PushButton { caption: T::DefaultCaption.get().into() },
        DesignTool::Signature => NewFieldKind::Signature,
        _ => NewFieldKind::Text { multiline: false, password: false, comb: false, max_len: None, file_select: false },
    };
    NewField::new(&name, kind, page, user_rect)
}

/// The spec that makes field `f` again (as far as the field's entries tell)
/// with its widget `widget` at `user_rect` of `page`.
pub fn spec_of(f: &Field, widget: usize, page: usize, user_rect: [f64; 4]) -> NewField {
    let fl = f.flags;
    let kind = match f.kind {
        FieldKind::Text => NewFieldKind::Text {
            multiline: f.multiline(),
            password: f.password(),
            comb: fl & field_flags::COMB != 0,
            max_len: f.max_len,
            file_select: fl & field_flags::FILE_SELECT != 0,
        },
        FieldKind::CheckBox => NewFieldKind::CheckBox { export: f.export_value(widget).unwrap_or_else(|| "Yes".into()) },
        FieldKind::Radio => NewFieldKind::Radio { export: f.export_value(widget).unwrap_or_else(|| "Choice1".into()) },
        FieldKind::Combo => NewFieldKind::Combo { options: f.options.clone(), editable: f.editable_combo() },
        FieldKind::List => NewFieldKind::List { options: f.options.clone(), multi_select: f.multi_select() },
        FieldKind::PushButton => NewFieldKind::PushButton { caption: String::new() },
        FieldKind::Signature => NewFieldKind::Signature,
    };
    let mut spec = NewField::new(&f.name, kind, page, user_rect);
    spec.tooltip = f.tooltip.clone();
    spec.default_value = f.default_values.first().cloned();
    if matches!(f.kind, FieldKind::Text | FieldKind::Combo | FieldKind::List) && !f.value.is_empty() {
        spec.value = Some(f.value.clone());
    }
    let da = pdfrust_annot::parse_da(f.da.as_deref().unwrap_or("/Helv 0 Tf 0 g"));
    spec.font = String::from_utf8_lossy(&da.font).into_owned();
    spec.font_size = da.size.max(0.0);
    spec.align = f.quadding.min(2);
    spec.flags = fl & (field_flags::READ_ONLY | field_flags::REQUIRED | field_flags::NO_EXPORT | field_flags::DO_NOT_SPELL_CHECK | field_flags::DO_NOT_SCROLL);
    spec
}

/// The handles of a rectangle (page space): corners and edge middles,
/// clockwise from the top left.
pub fn handles(r: Rect) -> [Point; 8] {
    let (cx, cy) = ((r.x0 + r.x1) * 0.5, (r.y0 + r.y1) * 0.5);
    [
        Point::new(r.x0, r.y0),
        Point::new(cx, r.y0),
        Point::new(r.x1, r.y0),
        Point::new(r.x1, cy),
        Point::new(r.x1, r.y1),
        Point::new(cx, r.y1),
        Point::new(r.x0, r.y1),
        Point::new(r.x0, cy),
    ]
}

/// The handle of `r` within `tol` of `p`.
pub fn handle_at(r: Rect, p: Point, tol: f64) -> Option<u8> {
    handles(r).iter().position(|h| (*h - p).hypot() <= tol).map(|i| i as u8)
}

/// `r` with handle `h` dragged to `to`, at least `min` across.
pub fn resize(r: Rect, h: u8, to: Point, min: f64) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (r.x0, r.y0, r.x1, r.y1);
    match h {
        0 => (x0, y0) = (to.x, to.y),
        1 => y0 = to.y,
        2 => (x1, y0) = (to.x, to.y),
        3 => x1 = to.x,
        4 => (x1, y1) = (to.x, to.y),
        5 => y1 = to.y,
        6 => (x0, y1) = (to.x, to.y),
        _ => x0 = to.x,
    }
    let mut n = Rect::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
    if n.width() < min {
        n.x1 = n.x0 + min;
    }
    if n.height() < min {
        n.y1 = n.y0 + min;
    }
    n
}

/// The rectangle a creation drag makes: the dragged box, or the tool's
/// default size at the press for a click.
pub fn created_rect(tool: DesignTool, from: Point, to: Point, click: f64) -> Rect {
    let r = Rect::from_points(from, to);
    if r.width() < click && r.height() < click {
        let (w, h) = tool.default_size();
        Rect::new(from.x, from.y, from.x + w, from.y + h)
    } else {
        let min = 6.0;
        Rect::new(r.x0, r.y0, r.x1.max(r.x0 + min), r.y1.max(r.y0 + min))
    }
}

/// The widgets of one page in reading order: rows (top to bottom, then
/// left to right) or columns.
pub fn order_by(boxes: &[&FieldBox], rows: bool) -> Vec<(usize, usize)> {
    let mut v: Vec<&FieldBox> = boxes.to_vec();
    if rows {
        v.sort_by(|a, b| a.rect.y0.round().total_cmp(&b.rect.y0.round()).then(a.rect.x0.total_cmp(&b.rect.x0)));
    } else {
        v.sort_by(|a, b| a.rect.x0.round().total_cmp(&b.rect.x0.round()).then(a.rect.y0.total_cmp(&b.rect.y0)));
    }
    v.iter().map(|b| (b.field, b.widget)).collect()
}

/// How a SubmitForm's data would be sent, in words.
pub fn submit_format(f: SubmitFormat) -> &'static str {
    match f {
        SubmitFormat::Fdf => "FDF",
        SubmitFormat::Xfdf => "XFDF",
        SubmitFormat::Html => T::SubmitHtml.get(),
        SubmitFormat::Pdf => "PDF",
    }
}

/// The file extension the saved data of a SubmitForm gets.
pub fn submit_ext(f: SubmitFormat) -> &'static str {
    match f {
        SubmitFormat::Fdf => "fdf",
        SubmitFormat::Xfdf => "xfdf",
        SubmitFormat::Html => "txt",
        SubmitFormat::Pdf => "pdf",
    }
}

// ------------------------------------------------------------- texts

pub use text::T;

pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        // The Form menu.
        Menu = "Form", "Obrazac";
        MenuHighlight = "Highlight fields", "Istakni polja";
        MenuRequired = "Highlight required fields", "Istakni obavezna polja";
        MenuExport = "Export data", "Izvezi podatke";
        MenuImport = "Import data…", "Uvezi podatke…";
        MenuExportComments = "Export comments", "Izvezi komentare";
        MenuImportComments = "Import comments…", "Uvezi komentare…";
        MenuFlatten = "Flatten…", "Spljošti…";
        MenuReset = "Reset form…", "Poništi obrazac…";
        MenuDesign = "Edit form", "Uredi obrazac";
        FdfItem = "FDF…", "FDF…";
        XfdfItem = "XFDF…", "XFDF…";
        CsvItem = "CSV…", "CSV…";
        MenuCalculate = "Calculate fields automatically", "Automatski izračunaj polja";
        CsvSeparator = "CSV separator", "Razdjelnik CSV-a";
        CsvComma = "Comma", "Zarez";
        CsvSemicolon = "Semicolon (Excel with a decimal comma)", "Točka-zarez (Excel s decimalnim zarezom)";
        CsvTab = "Tab", "Tabulator";
        NoForm = "This document has no form fields.", "Ovaj dokument nema polja obrasca.";

        // Notices.
        ScriptsNotice = "This form uses scripts Velor does not run; calculated fields may be out of date.", "Ovaj obrazac koristi skripte koje Velor ne pokreće; izračunata polja možda nisu ažurna.";
        Dismiss = "Dismiss", "Zatvori";
        Details = "Details", "Pojedinosti";
        // {0}: field names.
        RequiredNotice = "Required fields are empty: {0}", "Obavezna polja nisu ispunjena: {0}";
        XfaDynamic = "This is a dynamic XFA form. Velor cannot lay it out or fill it in; what the pages show may be a placeholder.", "Ovo je dinamički XFA obrazac. Velor ga ne može prikazati ni ispuniti; stranice možda prikazuju samo zamjenski sadržaj.";
        XfaNoFill = "This dynamic XFA form cannot be filled in here.", "Ovaj dinamički XFA obrazac ovdje nije moguće ispuniti.";

        // Data files.
        ExportTitle = "Export form data", "Izvoz podataka obrasca";
        ImportTitle = "Import form data", "Uvoz podataka obrasca";
        ExportCommentsTitle = "Export comments", "Izvoz komentara";
        ImportCommentsTitle = "Import comments", "Uvoz komentara";
        DataFiles = "Form data", "Podaci obrasca";
        FdfFiles = "FDF files", "FDF datoteke";
        XfdfFiles = "XFDF files", "XFDF datoteke";
        CsvFiles = "CSV files", "CSV datoteke";
        AllFiles = "All files", "Sve datoteke";
        ExportedTitle = "Exported", "Izvezeno";
        // {0}: file name.
        Exported = "Saved to {0}.", "Spremljeno u {0}.";
        ExportFailed = "The file could not be written: {0}", "Datoteku nije moguće zapisati: {0}";
        ImportFailed = "The data could not be imported", "Podatke nije moguće uvesti";
        UnknownFormat = "This is not an FDF, XFDF or CSV file.", "Ovo nije FDF, XFDF ni CSV datoteka.";
        ReadFailed = "The file could not be read: {0}", "Datoteku nije moguće pročitati: {0}";
        CommentsCsv = "Comments can be imported from FDF and XFDF files only.", "Komentari se mogu uvesti samo iz FDF i XFDF datoteka.";
        ImportedTitle = "Imported", "Uvezeno";
        // {0}: fields changed, {1}: fields that had the value already.
        ReportFieldsSet = "Fields changed: {0} (unchanged: {1})", "Promijenjena polja: {0} (nepromijenjena: {1})";
        // {0}: annotations added, {1}: replaced.
        ReportAnnots = "Comments added: {0} (replaced: {1})", "Dodani komentari: {0} (zamijenjeni: {1})";
        ReportUnknown = "Not in this form: {0}", "Nema ih u ovom obrascu: {0}";
        // {0}: the field, {1}: why.
        ReportRejected = "{0}: {1}", "{0}: {1}";
        ReportSkipped = "Not imported: {0}", "Nije uvezeno: {0}";
        ReportNothing = "Nothing was changed.", "Ništa nije promijenjeno.";
        CsvRowTitle = "Which row?", "Koji redak?";
        // {0}: the number of rows.
        CsvRowBody = "The file has {0} rows of values. Import row:", "Datoteka ima {0} redaka vrijednosti. Uvezi redak:";
        Import = "Import", "Uvezi";

        // Flatten.
        FlattenTitle = "Flatten", "Spljoštavanje";
        FlattenBody = "Flattening draws fields and comments into the page content: they can no longer be changed. You can undo it until you save; once saved, it is permanent.", "Spljoštavanje ucrtava polja i komentare u sadržaj stranice pa ih više nije moguće mijenjati. Do spremanja ga možete poništiti; nakon spremanja je trajno.";
        FlattenFields = "Form fields", "Polja obrasca";
        FlattenAnnots = "Comments and annotations", "Komentari i bilješke";
        FlattenBoth = "Both", "Oboje";
        AllPages = "All pages", "Sve stranice";
        PagesRange = "Pages", "Stranice";
        AllTypes = "All types", "Sve vrste";
        FlattenNoTypes = "Choose at least one type.", "Odaberite barem jednu vrstu.";
        FlattenButton = "Flatten", "Spljošti";
        FlattenedTitle = "Flattened", "Spljošteno";
        // {0}: count, {1}: the pages.
        FlattenDone = "Flattened: {0} (pages {1})", "Spljošteno: {0} (stranice {1})";
        FlattenUnprinted = "Removed (not printed): {0}", "Uklonjeno (ne ispisuje se): {0}";
        FlattenKept = "Left as they were (no appearance): {0}", "Ostavljeno kako je bilo (bez izgleda): {0}";
        FlattenFormGone = "The form has no fields left.", "Obrazac više nema polja.";
        FlattenFailed = "Flattening failed", "Spljoštavanje nije uspjelo";
        Cancel = "Cancel", "Odustani";
        Close = "Close", "Zatvori";

        // Reset.
        ResetTitle = "Reset the form?", "Poništiti obrazac?";
        ResetBody = "The fields go back to their default values. You can undo this.", "Polja se vraćaju na zadane vrijednosti. To možete poništiti.";
        ResetButton = "Reset", "Poništi";

        // Submit and import actions.
        SubmitTitle = "This form wants to send its data", "Ovaj obrazac želi poslati svoje podatke";
        SubmitBody = "Velor does not send form data. You can save the data the form would send to a file and send it yourself.", "Velor ne šalje podatke obrazaca. Podatke koje bi obrazac poslao možete spremiti u datoteku i sami ih poslati.";
        SubmitTo = "Address", "Adresa";
        SubmitAs = "Format", "Oblik";
        SubmitHtml = "HTML form data", "HTML podaci obrasca";
        SubmitSave = "Save the form data to a file…", "Spremi podatke obrasca u datoteku…";
        SubmitSaveTitle = "Save the form data", "Spremanje podataka obrasca";
        ImportDataTitle = "This form wants to import data", "Ovaj obrazac želi uvesti podatke";
        // {0}: the file named by the form.
        ImportDataBody = "The form names the file {0}. Velor does not open it by itself; choose the file to import, if you want to.", "Obrazac navodi datoteku {0}. Velor je ne otvara sam; ako želite, odaberite datoteku za uvoz.";
        ImportDataChoose = "Choose a file…", "Odaberi datoteku…";
        BrowseTip = "Choose a file", "Odaberite datoteku";
        Browse = "Browse…", "Pregledaj…";

        // XFA before saving.
        XfaTitle = "This form also has XFA data", "Ovaj obrazac ima i XFA podatke";
        XfaBody = "The form keeps its data twice: in its fields and in an XFA part other programs may read instead. Update the XFA data with your changes, or remove the XFA part so that every program shows the fields?", "Obrazac svoje podatke čuva dvaput: u poljima i u XFA dijelu koji drugi programi mogu čitati umjesto polja. Ažurirati XFA podatke vašim promjenama ili ukloniti XFA dio kako bi svi programi prikazivali polja?";
        XfaUpdate = "Update XFA data", "Ažuriraj XFA podatke";
        XfaRemove = "Remove XFA", "Ukloni XFA";
        XfaKeep = "Leave it", "Ostavi";

        // The designer.
        DesignBar = "Edit form", "Uređivanje obrasca";
        DSelect = "Select and move fields", "Odabir i pomicanje polja";
        DText = "Text field", "Tekstno polje";
        DMultiline = "Multi-line text field", "Višeretkovno tekstno polje";
        DCheckBox = "Check box", "Potvrdni okvir";
        DRadio = "Radio button", "Izborni gumb";
        DCombo = "Drop-down list", "Padajući popis";
        DList = "List box", "Okvir s popisom";
        DButton = "Button", "Gumb";
        DSignature = "Signature field", "Polje za potpis";
        DTabOrder = "Set tab order (click the fields in order)", "Redoslijed tabulatora (kliknite polja redom)";
        DDelete = "Delete the field  (Delete)", "Izbriši polje  (Delete)";
        DDuplicate = "Duplicate", "Udvostruči";
        DAlign = "Align", "Poravnaj";
        DAlignMenu = "Align the selected fields", "Poravnaj odabrana polja";
        DAlignLeft = "Align left edges", "Poravnaj lijeve rubove";
        DAlignRight = "Align right edges", "Poravnaj desne rubove";
        DAlignTop = "Align top edges", "Poravnaj gornje rubove";
        DAlignBottom = "Align bottom edges", "Poravnaj donje rubove";
        DAlignCentreH = "Centre horizontally", "Centriraj vodoravno";
        DAlignCentreV = "Centre vertically", "Centriraj okomito";
        DDistributeH = "Distribute horizontally", "Rasporedi vodoravno";
        DDistributeV = "Distribute vertically", "Rasporedi okomito";
        // {0}: a count.
        DSelectedCount = "{0} fields selected", "Odabrano polja: {0}";
        DClose = "Close form editing", "Zatvori uređivanje obrasca";
        DTabDone = "Apply order", "Primijeni redoslijed";
        DTabClear = "Start again", "Kreni ispočetka";
        DByRows = "Order by rows", "Po recima";
        DByColumns = "Order by columns", "Po stupcima";
        // {0}: fields clicked so far.
        DTabCount = "{0} in order", "{0} po redu";
        DefaultCaption = "Button", "Gumb";
        // {0}: a number.
        DefaultOption = "Option {0}", "Mogućnost {0}";
        DNoPermission = "The document's permissions do not allow changing its form.", "Dozvole dokumenta ne dopuštaju mijenjanje obrasca.";

        // The properties popover.
        PName = "Name", "Naziv";
        PTooltip = "Tooltip", "Opis";
        PDefault = "Default value", "Zadana vrijednost";
        POptions = "Options (one per line, value|text)", "Mogućnosti (jedna po retku, vrijednost|tekst)";
        PFontSize = "Font size (0: auto)", "Veličina slova (0: automatski)";
        PAlign = "Alignment", "Poravnanje";
        PLeft = "Left", "Lijevo";
        PCentre = "Centre", "Sredina";
        PRight = "Right", "Desno";
        PRequired = "Required", "Obavezno";
        PReadOnly = "Read only", "Samo za čitanje";
        PMultiline = "Multi-line", "Više redaka";
        PPassword = "Password", "Lozinka";
        PBorder = "Border", "Obrub";
        PBackground = "Background", "Pozadina";
        PCaption = "Caption", "Natpis";
        PApply = "Apply", "Primijeni";
        PCopyPages = "Copy to pages", "Kopiraj na stranice";
        PCopy = "Copy", "Kopiraj";
    } }

    /// Every table of the forms, redaction and sanitizing.
    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_formats_are_known_by_their_content() {
        assert_eq!(DataFormat::detect(b"%FDF-1.2\n1 0 obj"), Some(DataFormat::Fdf));
        assert_eq!(DataFormat::detect(b"\xEF\xBB\xBF  <?xml version=\"1.0\"?>\n<xfdf xmlns=\"http://ns.adobe.com/xfdf/\">"), Some(DataFormat::Xfdf));
        assert_eq!(DataFormat::detect(b"<html>"), None);
        assert_eq!(DataFormat::detect(b"ime;prezime\r\nAna;Horvat\r\n"), Some(DataFormat::Csv));
        assert_eq!(DataFormat::detect(b"%PDF-1.7"), None);
        assert_eq!(DataFormat::detect(b"\xff\xfe\x00"), None);
        assert_eq!(DataFormat::detect(b""), None);
    }

    #[test]
    fn widgets_line_up_and_spread_evenly() {
        let a = Rect::new(10.0, 10.0, 60.0, 30.0);
        let b = Rect::new(40.0, 50.0, 70.0, 60.0);
        let c = Rect::new(100.0, 90.0, 120.0, 100.0);
        let l = align(&[a, b, c], Align::Left);
        assert!(l.iter().all(|r| r.x0 == 10.0) && l[1].width() == 30.0 && l[1].y0 == 50.0);
        let r = align(&[a, b], Align::Right);
        assert_eq!(r[1].x1, 60.0);
        assert_eq!(align(&[a, b], Align::Bottom)[1].y1, 30.0);
        assert_eq!(align(&[a, b], Align::Top)[1].y0, 10.0);
        assert_eq!(align(&[a, b], Align::CentreH)[1].center().x, a.center().x);
        assert_eq!(align(&[a, b], Align::CentreV)[1].center().y, a.center().y);
        // Distributed: the outer two stay, the gaps are equal.
        let d = align(&[c, a, b], Align::DistributeH);
        assert_eq!((d[1].x0, d[0].x1), (10.0, 120.0));
        let gap1 = d[2].x0 - d[1].x1;
        let gap2 = d[0].x0 - d[2].x1;
        assert!((gap1 - gap2).abs() < 1e-9, "{gap1} {gap2}");
        assert_eq!(align(&[a, b], Align::DistributeH), vec![a, b], "two: nothing to spread");
        assert!(align(&[], Align::Left).is_empty());
        for x in Align::ALL {
            assert!(!x.name().is_empty() && x.needs() >= 2);
        }
    }

    #[test]
    fn moving_widgets_snap_to_the_others_edges() {
        let others = [Rect::new(100.0, 100.0, 200.0, 120.0)];
        // 3 points off the other's left edge and 2 below its top: snapped.
        let v = snap_offset(Rect::new(103.0, 150.0, 153.0, 170.0), &others, 4.0);
        assert_eq!((v.x, v.y), (-3.0, 0.0));
        let v = snap_offset(Rect::new(300.0, 98.0, 350.0, 118.0), &others, 4.0);
        assert_eq!((v.x, v.y), (0.0, 2.0));
        let v = snap_offset(Rect::new(300.0, 300.0, 350.0, 320.0), &others, 4.0);
        assert_eq!((v.x, v.y), (0.0, 0.0), "nothing near");
    }

    #[test]
    fn the_designer_selects_several_widgets() {
        let mut d = Designer::default();
        d.toggle((1, 0));
        d.toggle((2, 0));
        d.toggle((3, 0));
        assert_eq!(d.selection(), vec![(1, 0), (2, 0), (3, 0)]);
        assert!(d.several());
        d.toggle((1, 0));
        assert_eq!(d.selection(), vec![(2, 0), (3, 0)], "the next one leads");
        d.select_all_of(vec![(5, 0), (3, 0)], true);
        assert_eq!(d.selection(), vec![(2, 0), (3, 0), (5, 0)]);
        d.select_all_of(vec![(7, 1)], false);
        assert_eq!(d.selection(), vec![(7, 1)]);
        assert!(!d.several());
        let boxes: Vec<FieldBox> = Vec::new();
        assert!(marquee_pick(&boxes, 0, Rect::new(0.0, 0.0, 10.0, 10.0)).is_empty());
    }

    #[test]
    fn go_to_field_leaves_a_margin_inside_the_page() {
        assert_eq!(goto_point(Rect::new(100.0, 300.0, 200.0, 340.0), 40.0), Point::new(60.0, 260.0));
        assert_eq!(goto_point(Rect::new(10.0, 5.0, 20.0, 15.0), 40.0), Point::new(0.0, 0.0));
    }

    #[test]
    fn the_calculations_choice_is_one_prelude_op() {
        use crate::edit::Op;
        let keep = Op::XfaMode(pdfrust_annot::XfaSaveMode::Keep);
        let p = with_calculations(vec![keep.clone()], false);
        assert_eq!(p, vec![keep.clone(), Op::Calculations(false)]);
        assert_eq!(with_calculations(p.clone(), false), p, "not twice");
        assert_eq!(with_calculations(p, true), vec![keep], "on is the default: nothing to replay");
    }

    #[test]
    fn csv_separators_follow_the_language_until_chosen() {
        use crate::l10n::Lang;
        assert_eq!(default_csv_delimiter(Lang::Hr), ';');
        assert_eq!(default_csv_delimiter(Lang::En), ',');
        let mut f = FormState { csv: Some('\t'), ..Default::default() };
        assert_eq!(f.csv_delimiter(), '\t');
        assert_eq!(f.next().csv, Some('\t'), "kept for the next document of the tab");
        assert!(CSV_DELIMITERS.contains(&';') && CSV_DELIMITERS.contains(&'\t'));
    }

    #[test]
    fn reports_say_what_happened() {
        let r = ImportReport {
            fields_set: 2,
            unknown_fields: vec!["x".into(), "y".into()],
            rejected: vec![("datum".into(), "bad".into())],
            ..Default::default()
        };
        let lines = import_report_lines(&r);
        assert_eq!(lines[0], "Fields changed: 2 (unchanged: 0)");
        assert_eq!(lines[1], "Not in this form: x, y");
        assert_eq!(lines[2], "datum: bad");
        assert_eq!(import_report_lines(&ImportReport::default()), vec!["Nothing was changed.".to_string()]);
        let many: Vec<String> = (0..12).map(|i| format!("f{i}")).collect();
        assert!(list(&many).ends_with("…"));
    }

    #[test]
    fn flatten_options_from_the_dialog() {
        let mut d = FlattenDialog::default();
        let o = d.options(5).unwrap();
        assert!(o.fields && o.annotations && o.pages.is_none() && o.subtypes.is_none() && !o.signatures);
        d.what = 0;
        d.all_pages = false;
        d.range = "3-2, 2".into();
        let o = d.options(5).unwrap();
        assert!(o.fields && !o.annotations);
        assert_eq!(o.pages, Some(vec![1, 2]));
        d.range = "9".into();
        assert!(d.options(5).is_err());
        d.what = 1;
        d.all_pages = true;
        d.all_types = false;
        d.types.iter_mut().for_each(|t| t.1 = t.0 == "Ink");
        assert_eq!(d.options(5).unwrap().subtypes, Some(vec!["Ink".to_string()]));
        d.types.iter_mut().for_each(|t| t.1 = false);
        assert!(d.options(5).is_err());
    }

    #[test]
    fn designer_geometry() {
        let r = Rect::new(10.0, 10.0, 110.0, 30.0);
        assert_eq!(handle_at(r, Point::new(111.0, 31.0), 3.0), Some(4));
        assert_eq!(handle_at(r, Point::new(60.0, 10.5), 3.0), Some(1));
        assert_eq!(handle_at(r, Point::new(60.0, 20.0), 3.0), None);
        assert_eq!(resize(r, 4, Point::new(150.0, 50.0), 4.0), Rect::new(10.0, 10.0, 150.0, 50.0));
        // Dragged past the other side: turned, never empty.
        assert_eq!(resize(r, 7, Point::new(200.0, 0.0), 4.0), Rect::new(110.0, 10.0, 200.0, 30.0));
        assert_eq!(resize(r, 5, Point::new(0.0, 10.0), 4.0).height(), 4.0);
        // A click makes the default size; a drag the box.
        assert_eq!(created_rect(DesignTool::CheckBox, Point::new(5.0, 5.0), Point::new(6.0, 6.0), 3.0), Rect::new(5.0, 5.0, 19.0, 19.0));
        assert_eq!(created_rect(DesignTool::Text, Point::new(50.0, 40.0), Point::new(10.0, 20.0), 3.0), Rect::new(10.0, 20.0, 50.0, 40.0));
    }

    #[test]
    fn new_names_and_options() {
        let taken = vec!["Text1".to_string(), "Text2.a".to_string()];
        assert_eq!(new_name(&taken, "Text"), "Text3");
        assert_eq!(new_name(&[], "CheckBox"), "CheckBox1");
        let f = new_field(DesignTool::Radio, &taken, Some("Group4"), 2, 0, [0.0, 0.0, 10.0, 10.0]);
        assert_eq!(f.name, "Group4");
        assert_eq!(f.kind, NewFieldKind::Radio { export: "Choice3".into() });
        let o = parse_options("a\n\n b | Bee \nc|");
        assert_eq!(o, vec![("a".into(), "a".into()), ("b".into(), "Bee".into()), ("c".into(), "".into())]);
        assert_eq!(options_text(&o[..2]), "a\nb|Bee");
    }

    #[test]
    fn tab_order_by_rows_and_columns() {
        let b = |field: usize, x: f64, y: f64| FieldBox {
            field,
            widget: 0,
            page: 0,
            rect: Rect::new(x, y, x + 10.0, y + 10.0),
            kind: FieldKind::Text,
            name: String::new(),
            fillable: true,
            required_empty: false,
            hidden: false,
        };
        let (a, c, d) = (b(0, 100.0, 10.0), b(1, 10.0, 10.2), b(2, 10.0, 50.0));
        assert_eq!(order_by(&[&a, &c, &d], true), vec![(1, 0), (0, 0), (2, 0)]);
        assert_eq!(order_by(&[&a, &c, &d], false), vec![(1, 0), (2, 0), (0, 0)]);
    }

    /// A one-page document with fields made by the designer.
    fn form_session() -> EditSession {
        let doc = pdfrust_scene::Document::from_bytes(Arc::new(crate::edit::tests::one_page_pdf())).unwrap();
        let mut s = crate::edit::new_session(doc, b"").unwrap();
        let mut name = NewField::new("name", NewFieldKind::Text { multiline: false, password: false, comb: false, max_len: Some(5), file_select: false }, 0, [10.0, 60.0, 110.0, 80.0]);
        name.flags = field_flags::REQUIRED;
        name.tooltip = Some("Your name".into());
        s.add_field(&name).unwrap();
        s.add_field(&NewField::new("ok", NewFieldKind::CheckBox { export: "Yes".into() }, 0, [120.0, 60.0, 134.0, 74.0])).unwrap();
        s
    }

    #[test]
    fn boxes_and_specs_of_a_form() {
        let mut s = form_session();
        let boxes = field_boxes(&mut s);
        assert_eq!(boxes.len(), 2);
        let n = boxes.iter().find(|b| b.name == "name").unwrap();
        assert!(n.fillable && n.required_empty && n.kind == FieldKind::Text);
        assert!(n.rect.width() > 99.0 && n.rect.height() > 19.0);
        s.set_field_value(n.field, "Ana").unwrap();
        assert!(!field_boxes(&mut s).iter().any(|b| b.required_empty), "filled in: no longer outlined");
        let f = s.forms().fields[n.field].clone();
        let spec = spec_of(&f, 0, 0, [10.0, 60.0, 110.0, 80.0]);
        assert_eq!(spec.name, "name");
        assert_eq!(spec.tooltip.as_deref(), Some("Your name"));
        assert_eq!(spec.value.as_deref(), Some("Ana"));
        assert!(spec.flags & field_flags::REQUIRED != 0);
        assert!(matches!(spec.kind, NewFieldKind::Text { max_len: Some(5), .. }));
        // The popover's changes on top of it.
        let mut p = PropsEdit::of(n.field, 0, &f);
        assert_eq!(p.name, "name");
        p.name = "ime".into();
        p.required = false;
        p.read_only = true;
        p.background = true;
        let was = PropsEdit::of(n.field, 0, &f);
        let e = p.field_edit(&was);
        // Only what changed goes into the in-place edit (the name is
        // renamed on its own).
        assert_eq!(e.required, Some(false));
        assert_eq!(e.read_only, Some(true));
        assert_eq!(e.background, Some(Some([1.0; 3])));
        assert!(e.tooltip.is_none() && e.font_size.is_none() && e.border_color.is_none() && e.options.is_none());
        assert_eq!(was.field_edit(&was), pdfrust_annot::designer::FieldEdit::default(), "nothing changed: nothing to do");
        // Applied in place: the field keeps its index and its other entries.
        s.edit_field(n.field, &e).unwrap();
        let g = s.forms().fields[n.field].clone();
        assert!(g.read_only() && g.flags & field_flags::REQUIRED == 0);
        assert_eq!(g.tooltip.as_deref(), Some("Your name"));
    }
}
