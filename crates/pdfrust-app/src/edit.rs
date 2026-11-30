//! Editing in the reader: the annotation tools, the selected annotation,
//! the form field being filled in, and the state of saving.
//!
//! Nothing here costs anything until the user edits: [`Editor`] holds the
//! shown document (an `Arc`) and a few flags; the [`EditSession`] with the
//! changes is created on the first annotation, the first form field touched
//! or the first click on an annotation of a page that has some. Whether the
//! document has a form at all is looked up once, the first time the pointer
//! moves over a page (one lookup in the catalog), and the field tree is read
//! only then if there is one. The application side (input, saving, the
//! engine) is in `edit_app.rs`, the egui side in `editui.rs`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use pdfrust_core::kurbo::{Point, Rect};
use pdfrust_annot::{AnnotOp, Annotation, EditSession, FieldKind, Id, Markup, SignatureBlob, TextStyle};
use pdfrust_scene::Document;

use crate::annot_props::{PropChange, Props};
use crate::annot_tools::{Gesture, Group};
use crate::comments_panel::{CommentCmd, CommentsData};
use crate::l10n::Text as _;
use crate::stamps::StampChoice;

/// One change made to the document, as the editor asked the session for
/// it. Steps of them are what Undo takes back: the session is made again
/// from the file by running the steps before (`History::rebuild`), which
/// gives the same objects with the same numbers, so the steps after keep
/// referring to the right annotations.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// A highlight, underline or strike-out with its opacity (`/CA`, 1:
    /// opaque) given at creation: one change, one object written.
    Markup { page: usize, kind: Markup, rects: Vec<Rect>, color: [f32; 3], opacity: f32 },
    /// A squiggly underline with its opacity, made as `author`.
    Squiggly { page: usize, rects: Vec<Rect>, color: [f32; 3], opacity: f32, author: String },
    Note { page: usize, at: Point, text: String, color: [f32; 3] },
    Ink { page: usize, strokes: Vec<Vec<Point>>, color: [f32; 3], width: f64 },
    Delete { page: usize, id: Id },
    /// Delete a locked annotation (`/F` Locked), after "Delete anyway?".
    DeleteLocked { page: usize, id: Id },
    NoteText { id: Id, text: String },
    FieldValue { field: usize, value: String },
    /// Several options of a multi-select list box.
    FieldValues { field: usize, values: Vec<String> },
    /// A click on a check box or radio button (`EditSession::toggle_field`).
    FieldToggle { field: usize, widget: usize },
    /// A change of the annotation tools (shapes, free text, stamps,
    /// comments, edits of existing annotations ...), signed by `author`
    /// (the author setting when it was made: a replay signs it the same).
    Annot { op: AnnotOp, author: String },

    // Forms (`forms_app.rs`).
    /// A push button pressed (`EditSession::press_button`: its reset and
    /// hide actions; what leaves the form goes to the user, not replayed).
    PressButton { field: usize, widget: usize },
    /// Every field (or those named, or all but those) back to its default.
    ResetForm { fields: Vec<String>, exclude: bool },
    /// Form data or comments imported (`comments`: only the annotations of
    /// the file); a CSV file's row `row`.
    Import { format: crate::forms::DataFormat, data: Arc<Vec<u8>>, comments: bool, row: usize },
    Flatten(pdfrust_annot::flatten::FlattenOptions),
    /// What happens to an XFA form's data (a prelude of the history, see
    /// [`History::prelude`]).
    XfaMode(pdfrust_annot::XfaSaveMode),
    /// Calculated fields are worked out after a change, or not (a prelude
    /// of the history, like the XFA answer: it survives Undo).
    Calculations(bool),
    // The form designer.
    AddField(Box<pdfrust_annot::designer::NewField>),
    RenameField { field: usize, name: String },
    WidgetRect { field: usize, widget: usize, rect: [f64; 4] },
    DeleteField { field: usize },
    /// The field's properties changed in place (`EditSession::edit_field`:
    /// its scripts, actions, widgets and tab order stay).
    EditField { field: usize, edit: Box<pdfrust_annot::designer::FieldEdit> },
    TabOrder { page: usize, order: Vec<(usize, usize)> },
    DuplicateWidget { field: usize, widget: usize, pages: Vec<usize> },
}

/// What an [`Op`] reports besides its change.
#[derive(Debug, Clone, PartialEq)]
pub enum OpReport {
    None,
    /// A new annotation.
    Annot(Id),
    /// A new (or made again) field: its index.
    Field(usize),
    Import(pdfrust_annot::ImportReport),
    Flatten(pdfrust_annot::flatten::FlattenReport),
    Press(pdfrust_annot::actions::PressOutcome),
}

impl OpReport {
    fn id(self) -> Option<Id> {
        match self {
            OpReport::Annot(id) => Some(id),
            _ => None,
        }
    }
}

/// A session on `doc` opened with `password` (empty: none), with the
/// appearances of a `/NeedAppearances` form made (not a change of the
/// user's: the session is not dirty).
pub fn new_session(doc: Arc<Document>, password: &[u8]) -> Result<EditSession, String> {
    let mut s = EditSession::new_with_password(doc, password)?;
    s.set_author(&crate::annot_props::author());
    if s.needs_appearances() {
        let n = s.generate_appearances();
        log::info!("edit: NeedAppearances: {n} field appearances made");
    }
    Ok(s)
}

impl Op {
    /// Make the change in `s`; the new annotation's id for those that add one.
    pub fn run(&self, s: &mut EditSession) -> Result<Option<Id>, String> {
        self.run_report(s).map(OpReport::id)
    }

    /// [`Op::run`], with what the change reports.
    pub fn run_report(&self, s: &mut EditSession) -> Result<OpReport, String> {
        use crate::forms::DataFormat;
        let r = match self {
            Op::PressButton { field, widget } => return s.press_button(*field, *widget).map(OpReport::Press),
            Op::ResetForm { fields, exclude } => return s.reset_form(fields, *exclude).map(|_| OpReport::None),
            Op::Import { format, data, comments, row } => {
                let rep = match (format, comments) {
                    (DataFormat::Fdf, false) => s.import_fdf(data)?,
                    (DataFormat::Xfdf, false) => s.import_xfdf(data)?,
                    (DataFormat::Csv, _) => s.import_csv(&String::from_utf8_lossy(data), None, *row)?,
                    (DataFormat::Fdf, true) => s.import_annotations(&pdfrust_annot::fdf::parse(data)?.annotations),
                    (DataFormat::Xfdf, true) => s.import_annotations(&pdfrust_annot::xfdf::parse(data)?.annotations),
                };
                return Ok(OpReport::Import(rep));
            }
            Op::Flatten(o) => return s.flatten(o).map(OpReport::Flatten),
            Op::XfaMode(m) => return s.set_xfa_save_mode(*m).map(|_| OpReport::None).map_err(|e| e.to_string()),
            Op::Calculations(on) => {
                s.set_calculations_enabled(*on);
                return Ok(OpReport::None);
            }
            Op::AddField(spec) => return s.add_field(spec).map(OpReport::Field),
            Op::RenameField { field, name } => return s.rename_field(*field, name).map(|_| OpReport::None),
            Op::WidgetRect { field, widget, rect } => return s.set_widget_rect(*field, *widget, *rect).map(|_| OpReport::None),
            Op::DeleteField { field } => return s.delete_field(*field).map(|_| OpReport::None),
            Op::EditField { field, edit } => return s.edit_field(*field, edit).map(|_| OpReport::None),
            Op::TabOrder { page, order } => return s.set_tab_order(*page, order).map(|_| OpReport::None),
            Op::DuplicateWidget { field, widget, pages } => return s.duplicate_widget(*field, *widget, pages).map(|_| OpReport::None),
            other => other.run_annot(s)?,
        };
        Ok(r.map_or(OpReport::None, OpReport::Annot))
    }

    fn run_annot(&self, s: &mut EditSession) -> Result<Option<Id>, String> {
        match self {
            Op::Markup { page, kind, rects, color, opacity } => s.add_markup_with_opacity(*page, *kind, rects, *color, *opacity).map(Some),
            Op::Squiggly { page, rects, color, opacity, author } => {
                s.set_author(author);
                s.add_squiggly_with_opacity(*page, rects, *color, *opacity).map(Some)
            }
            Op::Note { page, at, text, color } => s.add_note(*page, *at, text, *color).map(Some),
            Op::Ink { page, strokes, color, width } => s.add_ink(*page, strokes, *color, *width).map(Some),
            Op::Delete { page, id } => s.delete_annotation(*page, *id).then_some(None).ok_or_else(|| "nothing selected".into()),
            Op::DeleteLocked { page, id } => s.delete_annotation_checked(*page, *id, true).map(|_| None),
            Op::NoteText { id, text } => s.set_annotation_text(*id, text).then_some(None).ok_or_else(|| "nothing selected".into()),
            Op::FieldValue { field, value } => s.set_field_value(*field, value).map(|_| None),
            Op::FieldValues { field, values } => {
                let v: Vec<&str> = values.iter().map(String::as_str).collect();
                s.set_field_values(*field, &v).map(|_| None)
            }
            Op::FieldToggle { field, widget } => s.toggle_field(*field, *widget).map(|_| None),
            Op::Annot { op, author } => {
                s.set_author(author);
                op.run(s)
            }
            // (The others are made by `run_report`.)
            _ => Ok(None),
        }
    }
}

/// Undo and redo of the changes of a session: steps of [`Op`]s (one per
/// user action; a highlight over several pages is one step).
#[derive(Debug, Default, Clone)]
pub struct History {
    undo: Vec<Vec<Op>>,
    redo: Vec<Vec<Op>>,
    /// The session has changes the steps do not describe (`--edit-demo`):
    /// it cannot be made again from them.
    pub off: bool,
    /// Settings of the session made before every step whenever it is made
    /// again (the XFA answer): not steps of their own, never undone.
    pub prelude: Vec<Op>,
}

impl History {
    /// `op` was made: a new step, or part of the last one (`join`).
    pub fn push(&mut self, op: Op, join: bool) {
        self.redo.clear();
        match self.undo.last_mut() {
            Some(last) if join => last.push(op),
            _ => self.undo.push(vec![op]),
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.off && !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.off && !self.redo.is_empty()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// A session on `doc` with every step but the last; the last waits for
    /// Redo. On failure nothing changes.
    pub fn undo(&mut self, doc: Arc<Document>, password: &[u8]) -> Result<EditSession, String> {
        if !self.can_undo() {
            return Err("nothing to undo".into());
        }
        let step = self.undo.pop().expect("a step");
        match Self::rebuild(doc, password, &self.prelude, &self.undo) {
            Ok(s) => {
                self.redo.push(step);
                Ok(s)
            }
            Err(e) => {
                self.undo.push(step);
                Err(e)
            }
        }
    }

    /// Make the step taken back last again in `s`. On failure `s` may have
    /// part of it; the caller makes the session again with [`History::rebuild_all`].
    pub fn redo(&mut self, s: &mut EditSession) -> Result<(), String> {
        if !self.can_redo() {
            return Err("nothing to redo".into());
        }
        let step = self.redo.pop().expect("a step");
        for op in &step {
            op.run(s)?;
        }
        self.undo.push(step);
        Ok(())
    }

    /// A session on `doc` with every step not taken back.
    pub fn rebuild_all(&self, doc: Arc<Document>, password: &[u8]) -> Result<EditSession, String> {
        Self::rebuild(doc, password, &self.prelude, &self.undo)
    }

    /// Run the prelude in a session made anew (failures are only logged).
    pub fn run_prelude(prelude: &[Op], s: &mut EditSession) {
        for op in prelude {
            if let Err(e) = op.run_report(s) {
                log::warn!("edit: {e}");
            }
        }
    }

    fn rebuild(doc: Arc<Document>, password: &[u8], prelude: &[Op], steps: &[Vec<Op>]) -> Result<EditSession, String> {
        let mut s = new_session(doc, password)?;
        Self::run_prelude(prelude, &mut s);
        for op in steps.iter().flatten() {
            op.run(&mut s)?;
        }
        Ok(s)
    }
}


/// The annotation tool the pointer uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Tool {
    /// Select text, click annotations and fields (the reader's normal mode).
    #[default]
    None,
    Highlight,
    Underline,
    StrikeOut,
    /// A click places a sticky note.
    Note,
    /// Drag to draw.
    Ink,
    Squiggly,
    /// Text to insert (after the selection, or where clicked).
    Caret,
    /// The selection struck out with text to put instead.
    Replace,
    Line,
    Arrow,
    Rect,
    Ellipse,
    Polygon,
    Polyline,
    Cloud,
    TextBox,
    /// Click and type.
    Typewriter,
    Callout,
    Stamp,
    /// Fill & Sign: a saved signature.
    Signature,
    /// Mark for redaction (the selection, search results, or a box).
    Redact,
    Link,
    /// Measuring: a dimension line, a polyline's length, a polygon's area.
    Distance,
    Perimeter,
    Area,
}

impl Tool {
    /// Marks the text selection (applies at once to a selection made).
    pub fn is_markup(self) -> bool {
        matches!(self, Tool::Highlight | Tool::Underline | Tool::StrikeOut | Tool::Squiggly | Tool::Replace)
    }
}

/// The free text being written over the page (a new text box, typewriter
/// text or callout, or an existing free text's contents).
#[derive(Debug, Clone, PartialEq)]
pub struct TextEditing {
    pub page: usize,
    /// Page space.
    pub rect: Rect,
    pub text: String,
    pub original: String,
    pub tool: Tool,
    /// A callout's tip.
    pub tip: Option<Point>,
    /// An existing annotation.
    pub id: Option<Id>,
    pub style: TextStyle,
    /// Runs left in which the text field asks for the keyboard focus.
    pub focus: u8,
}

/// Annotations copied (`Ctrl+C`): clipboard blobs of the session and
/// where their centres were. Shared by every tab.
#[derive(Debug, Clone)]
pub struct ClipItem {
    pub blob: Arc<Vec<u8>>,
    pub page: usize,
    pub centre: Point,
}

pub static CLIPBOARD: std::sync::Mutex<Vec<ClipItem>> = std::sync::Mutex::new(Vec::new());

/// What the interface shows of the editor (copied into `UiInput`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UiState {
    /// A document is shown that can be edited.
    pub available: bool,
    /// There are unsaved changes.
    pub dirty: bool,
    /// The annotation toolbar is open.
    pub strip: bool,
    pub tool: Tool,
    pub color: usize,
    /// An annotation is selected (Delete removes it).
    pub selected: bool,
    pub saving: bool,
    /// Text is selected (a markup tool applies to it at once).
    pub has_text_selection: bool,
    /// Undo / Redo have a step to take.
    pub can_undo: bool,
    pub can_redo: bool,
    /// The document's permissions (or its certification) do not allow
    /// adding comments: the annotation tools are off, with this reason.
    pub annotate_denied: Option<&'static str>,
    /// The forms: the document has a form, the designer is on, the
    /// highlight toggles.
    pub has_form: bool,
    pub form_design: bool,
    pub highlight_fields: bool,
    pub highlight_required: bool,
    /// Calculated fields are worked out automatically (Form menu).
    pub calculate: bool,
    /// The separator of exported CSV form data.
    pub csv_delimiter: char,
    /// Redaction marks of the session (`None`: not counted yet).
    pub redact_marks: Option<usize>,
    /// A redaction or sanitizing runs.
    pub rewriting: bool,
}

/// What the user asked for in the editing interface.
#[derive(Debug, Clone, PartialEq)]
pub enum EditAction {
    Save,
    SaveAs,
    ToggleStrip,
    Tool(Tool),
    Color(usize),
    DeleteSelected,
    /// The note popup was closed (its text is committed).
    CloseNote,
    /// The focused text field (field, widget): commit, or go back to the
    /// value it had.
    FieldCommit(usize, usize),
    FieldCancel,
    /// Tab / Shift+Tab in a field.
    FieldNext(bool),
    /// A choice field: the export value chosen.
    FieldChoose(String),
    /// A multi-select list box: the export values selected now; the list
    /// stays open (Ctrl / Shift click) or closes.
    FieldChooseMany(Vec<String>, bool),
    Prompt(PromptAnswer),
    DismissMessage,
    Undo,
    Redo,
    /// The answer to "This document is signed; edit it anyway?".
    SignedAnswer(bool),
    /// The answer to "Delete the locked annotation anyway?".
    DeleteLockedAnswer(bool),
    /// A change in the property bar: to the selection (one undo step for
    /// changes of the same property in a row), or to the active tool.
    Props(PropChange),
    /// Make the properties shown the default of their tool.
    MakeDefault,
    /// Back to the built-in properties of the active tool.
    ResetDefault,
    /// The measuring scale: real units per millimetre, unit.
    Scale(f64, String),
    /// Mark every search result for redaction.
    RedactSearch,
    /// The link dialog's answer (`None`: cancelled).
    LinkAnswer(Option<pdfrust_annot::LinkTarget>),
    /// Stamp with this (the stamp tool is chosen).
    Stamp(StampChoice),
    /// Choose an image, a PDF for the stamp tool.
    StampImage,
    StampPdf,
    /// The signature pad: open, closed, a drawn signature (pad points).
    SignaturePad,
    SignaturePadClose,
    SignatureSave(Vec<Vec<[f32; 2]>>),
    /// A signature from an image file.
    SignatureImage,
    /// Place saved signature `i`; forget it.
    SignaturePick(usize),
    SignatureForget(usize),
    /// The free text being written: put it in, or drop it.
    TextCommit,
    TextCancel,
    /// A command of the page's right-click menu.
    Context(crate::context_menu::Cmd),
    CloseContext,
    /// The Comments panel.
    Comment(CommentCmd),
    /// The author annotations are signed with (empty: the Windows user).
    Author(String),
    /// The form features (`forms_app.rs`).
    Form(crate::forms::FormCmd),
    /// Applying redactions (`redact_ui.rs`).
    Redact(crate::redact_ui::RedactCmd),
    /// Removing hidden information (`sanitize_ui.rs`).
    Sanitize(crate::sanitize_ui::SanitizeCmd),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptAnswer {
    Save,
    Discard,
    Cancel,
}

/// What waits for the answer to "Save changes?".
#[derive(Debug, Clone, PartialEq)]
pub enum Pending {
    Close,
    Open(PathBuf),
    /// Close the shown tab (`app/tabs.rs`).
    CloseTab,
}

/// The selected annotation.
#[derive(Debug, Clone, PartialEq)]
pub struct Selected {
    pub page: usize,
    pub id: pdfrust_annot::Id,
    /// Page space.
    pub rect: Rect,
    /// The popup with the text is shown.
    pub note: bool,
    /// The popup edits a markup's comment (`AnnotOp::Comment`), not a
    /// sticky note's text.
    pub comment: bool,
    pub author: String,
    /// The note's text as edited in the popup.
    pub text: String,
    pub original: String,
    /// The popup's text field asks for the keyboard focus (runs left).
    pub focus: u8,
}

/// The form field being filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldFocus {
    pub field: usize,
    pub widget: usize,
    pub page: usize,
    /// Page space.
    pub rect: Rect,
    pub kind: FieldKind,
    pub text: String,
    pub original: String,
    pub multiline: bool,
    pub password: bool,
    pub max_len: Option<usize>,
    /// (export value, shown text) of a choice field.
    pub options: Vec<(String, String)>,
    /// Font size of the field in points (0: fit the box).
    pub font_size: f64,
    /// Runs left in which the text field asks for the keyboard focus.
    pub focus: u8,
    /// A list box: every value selected (several with `multi`).
    pub values: Vec<String>,
    /// A list box where several options may be selected (Ctrl / Shift click).
    pub multi: bool,
    /// The option a Shift click extends the selection from.
    pub anchor: Option<usize>,
    /// A combo box the user may type a value of their own into.
    pub editable: bool,
    /// A text field in `max_len` equal cells.
    pub comb: bool,
    /// The value is a file name (a Browse… button picks it).
    pub file_select: bool,
    /// Why the value typed was refused (shown next to the field, which
    /// keeps the focus).
    pub error: Option<String>,
}

/// A freehand stroke being drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct InkDrag {
    pub page: usize,
    /// Page space.
    pub points: Vec<Point>,
}

/// The view to show again after a saved document is opened anew.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewSnapshot {
    pub rotation: pdfrust_core::Rotation,
    pub fit: Option<crate::viewport::Fit>,
    /// Fit height was on (`Viewport::fits_height`; not a `Fit`).
    pub fit_height: bool,
    pub zoom_relative: f64,
    /// Point of document space in the middle of the view.
    pub centre: Point,
    pub page: Option<usize>,
}

/// Every text of editing (messages, the annotation toolbar, the menu
/// entries, "Save changes?"), in English and Croatian.
pub mod text {
    use crate::l10n::{texts, Text};

    texts! { pub enum T {
        SaveFailed = "The document could not be saved.", "Dokument nije moguće spremiti.";
        UndoFailed = "The previous version could not be put back.", "Prethodnu verziju nije moguće vratiti.";
        UndoChanged = "The file was changed after that step (saved again or by another program), so it can no longer be undone.", "Datoteka je promijenjena nakon tog koraka (ponovno spremljena ili iz drugog programa), pa ga više nije moguće poništiti.";
        SavedCopyKept = "Your changes are still open; try saving again or save a copy elsewhere.", "Promjene su i dalje otvorene; pokušajte ponovno spremiti ili spremite kopiju na drugo mjesto.";
        CannotEdit = "This document cannot be changed.", "Ovaj dokument nije moguće mijenjati.";
        // {0}: the file name.
        PromptTitle = "Save changes to {0}?", "Spremiti promjene u {0}?";
        PromptSave = "Save", "Spremi";
        PromptDiscard = "Don't save", "Nemoj spremiti";
        PromptCancel = "Cancel", "Odustani";
        PromptBody = "Your changes will be lost if you don't save them.", "Ako ih ne spremite, promjene će se izgubiti.";
        Ok = "OK", "U redu";

        // The annotation toolbar (tooltips).
        TipHighlight = "Highlight text", "Istakni tekst";
        TipUnderline = "Underline text", "Podcrtaj tekst";
        TipStrikeOut = "Strike out text", "Precrtaj tekst";
        TipNote = "Add a note (click on the page)", "Dodaj bilješku (kliknite na stranicu)";
        TipDraw = "Draw", "Crtanje";
        TipAnnotate = "Annotate", "Komentiraj";
        TipDelete = "Delete the selected annotation  (Delete)", "Izbriši odabrani komentar  (Delete)";
        TipCloseBar = "Close the annotation toolbar", "Zatvori alatnu traku za komentare";
        Yellow = "Yellow", "Žuta";
        Green = "Green", "Zelena";
        Blue = "Blue", "Plava";
        Pink = "Pink", "Ružičasta";
        Red = "Red", "Crvena";

        // The main menu.
        MenuSave = "Save", "Spremi";
        MenuSaveAs = "Save as…", "Spremi kao…";
        MenuSaveCopy = "Save a copy…", "Spremi kopiju…";
        MenuAnnotate = "Annotate", "Komentiraj";
        MenuHighlight = "Highlight", "Istakni";
        MenuUnderline = "Underline", "Podcrtaj";
        MenuStrikeOut = "Strike out", "Precrtaj";
        MenuNote = "Add a note", "Dodaj bilješku";
        MenuDraw = "Draw", "Crtaj";
        MenuDelete = "Delete annotation", "Izbriši komentar";
        MenuToolbar = "Annotation toolbar", "Alatna traka za komentare";

        // The note popup.
        NoteHint = "Write a note", "Napišite bilješku";
        NoteDelete = "Delete", "Izbriši";
        NoteDone = "Done", "Gotovo";

        // The save dialog.
        SaveAsTitle = "Save as", "Spremi kao";
        SaveCopyTitle = "Save a copy", "Spremi kopiju";
        PdfDocuments = "PDF documents", "PDF dokumenti";

        // What `pdfrust_annot` reports, in the interface language.
        AnnotEncrypted = "This document is encrypted; changes to it cannot be saved.", "Ovaj je dokument šifriran; promjene u njemu nije moguće spremiti.";
        AnnotCannotSave = "Changes to this document cannot be saved: {0}.", "Promjene ovog dokumenta nije moguće spremiti: {0}.";
        AnnotIndirectPage = "Page {0} of this document is not an indirect object; it cannot be edited.", "Stranica {0} ovog dokumenta nije neizravni objekt pa je nije moguće uređivati.";
        AnnotOutOfRange = "page {0} is out of range", "stranica {0} ne postoji";
        AnnotNothingSelected = "nothing selected", "ništa nije odabrano";
        AnnotNothingDrawn = "nothing drawn", "ništa nije nacrtano";
        AnnotNoField = "no such field", "to polje ne postoji";
        AnnotFieldLocked = "this field cannot be changed", "ovo polje nije moguće mijenjati";
        AnnotFieldMissing = "the field is missing", "polje nedostaje";
        AnnotNoWidget = "no such widget", "taj element obrasca ne postoji";
        AnnotWidgetMissing = "a widget is missing", "nedostaje element obrasca";
        AnnotDamaged = "the cross-reference data of this file is damaged", "podaci o unakrsnim referencama ove datoteke su oštećeni";

        // Saving, more.
        ReopenFailed = "The file could not be opened again, so the changes cannot be saved.", "Datoteku nije bilo moguće ponovno otvoriti pa promjene nije moguće spremiti.";
        AppendFailed = "Appending the changes to the file failed.", "Dodavanje promjena u datoteku nije uspjelo.";
        FileChanged = "the file was changed by another program", "datoteku je promijenio drugi program";
        PageToolsTitle = "Save your changes first", "Najprije spremite promjene";
        PageToolsBody = "The page tools work on the file as it is saved; save the changes to it (or undo them) first.", "Alati za stranice rade s datotekom kako je spremljena; najprije spremite promjene (ili ih poništite).";

        // A signed document.
        SignedTitle = "This document is signed", "Ovaj je dokument potpisan";
        SignedBody = "Changing it makes its digital signatures (or its certification) no longer valid for the changed document. Edit it anyway?", "Promjene čine njegove digitalne potpise (ili certifikaciju) nevažećima za promijenjeni dokument. Želite li ga ipak uređivati?";
        SignedEdit = "Edit anyway", "Ipak uređuj";

        // A locked annotation the user asked to delete.
        LockedDeleteTitle = "Delete the locked annotation?", "Izbrisati zaključani komentar?";
        LockedDeleteBody = "The annotation is locked against changes. Delete it anyway?", "Komentar je zaključan protiv izmjena. Želite li ga ipak izbrisati?";
        LockedDelete = "Delete anyway", "Ipak izbriši";
        SignedCertifiedBody = "This document is certified, and its certification does not allow this change: the certification will no longer be valid for the changed document. Edit it anyway?", "Ovaj je dokument certificiran i certifikacija ne dopušta ovu promjenu: za promijenjeni dokument certifikacija više neće biti valjana. Želite li ga ipak uređivati?";

        // Permissions of an encrypted document.
        NoPermAnnotate = "The document's permissions do not allow adding comments.", "Dozvole dokumenta ne dopuštaju dodavanje komentara.";
        NoPermFill = "The document's permissions do not allow filling in its form.", "Dozvole dokumenta ne dopuštaju ispunjavanje obrasca.";
        NoCertAnnotate = "The document's certification does not allow adding comments.", "Certifikacija dokumenta ne dopušta dodavanje komentara.";
        CopyDeniedTitle = "Copying is not allowed", "Kopiranje nije dopušteno";
        CopyDeniedBody = "The document's permissions do not allow copying its text.", "Dozvole dokumenta ne dopuštaju kopiranje teksta.";
        AnnotNoPermComments = "the document's permissions do not allow adding or changing comments", "dozvole dokumenta ne dopuštaju dodavanje ni mijenjanje komentara";
        AnnotNoPermFill = "the document's permissions do not allow filling in its form", "dozvole dokumenta ne dopuštaju ispunjavanje obrasca";

        // Menu entries (main menu).
        MenuUndo = "Undo", "Poništi";
        MenuRedo = "Redo", "Ponovi";
        TipUndo = "Undo  (Ctrl+Z)", "Poništi  (Ctrl+Z)";
        TipRedo = "Redo  (Ctrl+Y)", "Ponovi  (Ctrl+Y)";
        // A list box with several choices.
        ListHint = "Ctrl+click: choose several, Shift+click: a range", "Ctrl+klik: više stavki, Shift+klik: raspon";
        ComboHint = "Type a value", "Upišite vrijednost";
    } }

    /// A message of `pdfrust_annot` (or several, one per line) in the
    /// interface language; unknown ones (from the system) stay as they are.
    pub fn annot_message(msg: &str) -> String {
        msg.lines().map(annot_line).collect::<Vec<_>>().join("\n")
    }

    fn annot_line(line: &str) -> String {
        let fixed = [
            T::AnnotEncrypted,
            T::AnnotNothingSelected,
            T::AnnotNothingDrawn,
            T::AnnotNoField,
            T::AnnotFieldLocked,
            T::AnnotFieldMissing,
            T::AnnotNoWidget,
            T::AnnotWidgetMissing,
            T::AnnotDamaged,
            T::AnnotNoPermComments,
            T::AnnotNoPermFill,
        ];
        if let Some(t) = fixed.iter().find(|t| t.get_in(crate::l10n::Lang::En) == line) {
            return t.get().to_owned();
        }
        // Texts with one value: the English text around `{0}`.
        for t in [T::AnnotCannotSave, T::AnnotIndirectPage, T::AnnotOutOfRange] {
            let en = t.get_in(crate::l10n::Lang::En);
            if let Some((head, tail)) = en.split_once("{0}") {
                if line.len() >= head.len() + tail.len() && line.starts_with(head) && line.ends_with(tail) {
                    let value = &line[head.len()..line.len() - tail.len()];
                    return t.fill(&[&value]);
                }
            }
        }
        line.to_owned()
    }

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
        // The tables of the forms, redaction and sanitizing.
        crate::forms::text::check_texts();
        crate::redact_ui::text::check_texts();
        crate::sanitize_ui::text::check_texts();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn library_messages_are_translated() {
            check_texts();
            assert_eq!(annot_message("nothing drawn"), "nothing drawn");
            crate::l10n::set_lang(crate::l10n::Lang::Hr);
            assert_eq!(annot_message("nothing drawn"), "ništa nije nacrtano");
            assert_eq!(
                annot_message("Page 3 of this document is not an indirect object; it cannot be edited."),
                "Stranica 3 ovog dokumenta nije neizravni objekt pa je nije moguće uređivati."
            );
            assert_eq!(annot_message("Access is denied. (os error 5)\nx"), "Access is denied. (os error 5)\nx");
            crate::l10n::set_lang(crate::l10n::Lang::En);
        }
    }
}

#[derive(Default)]
pub struct Editor {
    /// The shown document as it was opened.
    pub doc: Option<Arc<Document>>,
    pub path: Option<PathBuf>,
    /// Created on the first change (or the first click on an annotation or
    /// form field).
    pub session: Option<EditSession>,
    /// Why this document cannot be edited (once tried).
    pub unavailable: Option<String>,
    pub strip: bool,
    pub tool: Tool,
    pub color: usize,
    pub selected: Option<Selected>,
    pub field: Option<FieldFocus>,
    pub ink: Option<InkDrag>,
    /// The widget under the pointer: page and page-space rectangle.
    pub hover: Option<(usize, Rect)>,
    /// Whether the document was checked for a form, and the answer.
    pub form_checked: bool,
    pub has_form: bool,
    pub pending: Option<Pending>,
    /// "Save changes to <name>?" is shown.
    pub prompt: bool,
    /// An error to show.
    pub message: Option<(String, String)>,
    /// [`Self::message`] is about the file being opened again (an undo of
    /// a tool's write that failed): it stays when that file is shown.
    pub message_for_reopen: bool,
    /// Locked annotations of a page the user asked to delete: "Delete
    /// anyway?" is shown (nothing is deleted without that answer).
    pub delete_locked: Option<(usize, Vec<Id>)>,
    pub saving: bool,
    /// Leave the application (after the prompt).
    pub exit: bool,
    /// After the save: open this file and show it as `view` was.
    pub reopen_view: Option<ViewSnapshot>,
    /// `--edit-demo`: edits to make once the document is shown.
    pub demo: bool,
    /// The first change of this document was shown (the preview cache was
    /// turned off for it).
    pub cache_off: bool,
    /// The editor's floating interface over the page area, window pixels.
    pub covers: Vec<[f64; 4]>,
    /// Cursor over the page (see `editui::Geometry::cursor`).
    pub cursor: u8,
    /// Changes of a save that could not replace the file, for the file
    /// opened again.
    pub carry: Option<pdfrust_annot::Changes>,
    /// The file `carry` belongs to (it goes onto that file only).
    pub carry_path: Option<PathBuf>,
    /// The document with the changes as last shown (what printing and
    /// prepress get); `None` without changes.
    pub edited: Option<Arc<Document>>,
    /// Undo / Redo of the session's changes.
    pub history: History,
    /// The user agreed to change this (signed) document.
    pub sign_ok: bool,
    /// "This document is signed; edit it anyway?" is shown.
    pub sign_prompt: bool,
    /// A note's text, waiting for the answer to that question.
    pub sign_note: Option<Selected>,
    /// `--edit-script` steps not run yet.
    pub script: std::collections::VecDeque<String>,
    /// Frames the script waits before its next step.
    pub script_wait: u32,
    /// The password the document was opened with (an encrypted one), for
    /// editing it, the page tools and opening the same file again. Kept for
    /// as long as the tab shows the document; wiped when dropped.
    pub password: Option<crate::password::Secret>,
    /// Version, encryption, permissions ... for the properties
    /// (`docinfo.rs`), read when the document is shown.
    pub info: crate::docinfo::DocProps,
    /// The digital signatures as the session sees them (read once, on the
    /// first change).
    pub sigs: Option<pdfrust_annot::Signatures>,
    /// Watches the shown file for changes by other programs (one per tab:
    /// the editor is parked with its tab).
    pub watch: Option<crate::filewatch::FileWatch>,
    /// The file changed on disk (the notice shows until answered).
    pub file_change: Option<crate::filewatch::Change>,

    // The annotation tools (`annot_tools.rs` and friends).
    /// More selected annotations (on the page of `selected`).
    pub also: Vec<Id>,
    /// The selected annotations as read from the session (`selected` first).
    pub sel_annots: Vec<Annotation>,
    /// A drag or a series of clicks in progress.
    pub gesture: Option<Gesture>,
    /// The last press on a page: time, window position (double clicks),
    /// page and point.
    pub last_press: Option<(f64, Point, usize, Point)>,
    /// The free text being written.
    pub text: Option<TextEditing>,
    /// The page's right-click menu.
    pub context: Option<crate::context_menu::Menu>,
    /// The new link's dialog.
    pub link_dialog: Option<crate::annot_props::LinkDialog>,
    /// The tools' properties in this run (from their defaults on first use).
    pub props: HashMap<Tool, Props>,
    /// The tool of each toolbar group used last.
    pub group_last: HashMap<Group, Tool>,
    pub stamp: StampChoice,
    /// The saved signatures (read on first use) and the one placed.
    pub signatures: Option<Vec<SignatureBlob>>,
    pub signature: Option<usize>,
    pub pad: Option<crate::stamps::Pad>,
    /// What the Comments panel shows (made again after each change).
    pub comments: Option<Arc<CommentsData>>,
    /// The panel opens the reply box of this annotation.
    pub comments_reply: Option<Id>,
    /// The last change of the property bar: its property, the annotations,
    /// when (changes in a row are one undo step).
    pub last_prop: Option<(u8, Vec<Id>, f64)>,

    /// The form features: highlights, notices, dialogs, XFA, the designer.
    pub forms: crate::forms::FormState,
    /// Redaction marks of the session per page (`None`: not counted).
    pub redact_marks: Option<Vec<(usize, usize)>>,
    /// "Apply redactions" and "Remove hidden information" (their dialogs,
    /// workers and reports).
    pub redact: Option<crate::redact_ui::RedactDialog>,
    pub sanitize: Option<crate::sanitize_ui::SanitizeDialog>,
}

impl Editor {
    pub fn new() -> Self {
        Self { color: 0, ..Default::default() }
    }

    /// A new document is shown (or none): everything is forgotten, except
    /// the changes of a save that could not replace the file (`carry`),
    /// with their undo steps and the message about them, until they are
    /// put onto the file opened again.
    pub fn set_document(&mut self, doc: Option<Arc<Document>>, path: Option<PathBuf>) {
        let (strip, tool, color, demo, reopen) = (self.strip, self.tool, self.color, self.demo, self.reopen_view);
        // The tools' choices are the user's, not the document's.
        let (props, group_last, stamp) = (std::mem::take(&mut self.props), std::mem::take(&mut self.group_last), std::mem::take(&mut self.stamp));
        let (signatures, signature) = (self.signatures.take(), self.signature);
        let (carry, exit, script) = (self.carry.take(), self.exit, std::mem::take(&mut self.script));
        let keep = carry.is_some();
        let same_file = path.is_some() && path == self.path;
        let keep_message = keep || (self.message_for_reopen && same_file);
        let (carry_path, message) = (self.carry_path.take(), if keep_message { self.message.take() } else { None });
        let history = if keep { std::mem::take(&mut self.history) } else { History::default() };
        // Agreeing to change a signed document holds for the same file
        // opened again (after a save).
        let sign_ok = self.sign_ok && path.is_some() && path == self.path;
        // The form toggles and XFA answers are the user's; the dialogs of a
        // redaction or sanitizing hold for the same file opened again.
        let same = path.is_some() && path == self.path;
        let forms = self.forms.next();
        let prelude = if same { std::mem::take(&mut self.history.prelude) } else { Vec::new() };
        let (redact, sanitize) = if same { (self.redact.take(), self.sanitize.take()) } else { (None, None) };
        *self = Self::new();
        self.forms = forms;
        self.redact = redact;
        self.sanitize = sanitize;
        self.carry = carry;
        self.carry_path = if keep { carry_path } else { None };
        self.message = message;
        self.history = history;
        if self.history.prelude.is_empty() {
            self.history.prelude = prelude;
        }
        self.sign_ok = sign_ok;
        self.exit = exit;
        self.script = script;
        self.strip = strip;
        self.tool = tool;
        self.color = color;
        self.demo = demo;
        self.reopen_view = reopen;
        self.props = props;
        self.group_last = group_last;
        self.stamp = stamp;
        self.signatures = signatures;
        self.signature = signature;
        self.doc = doc;
        self.path = path;
    }

    /// The properties `t` draws with now.
    pub fn props_of(&self, t: Tool) -> Props {
        self.props.get(&t).cloned().unwrap_or_else(|| crate::annot_props::default_props(t))
    }

    /// The selected annotations' ids (the first one first).
    pub fn selection_ids(&self) -> Vec<Id> {
        let mut v: Vec<Id> = self.selected.iter().map(|s| s.id).collect();
        for &id in &self.also {
            if !v.contains(&id) {
                v.push(id);
            }
        }
        v
    }

    /// Nothing selected any more.
    pub fn deselect(&mut self) {
        self.selected = None;
        self.also.clear();
        self.sel_annots.clear();
        self.comments = None;
    }

    /// The saved signatures (read from the data folder on first use).
    /// (One list for the whole run, `stamps::saved`: a signature saved in
    /// another tab is here too.)
    pub fn signature_list(&mut self) -> &mut Vec<SignatureBlob> {
        self.signatures.insert(crate::stamps::saved())
    }

    /// What the Comments tab shows, made again after a change (`None`
    /// without a document). Reading the comments needs the session.
    pub fn comments_view(&mut self) -> Option<Arc<CommentsData>> {
        if let Some(c) = &self.comments {
            return Some(c.clone());
        }
        self.doc.as_ref()?;
        let reply_to = self.comments_reply;
        let selected = self.selection_ids();
        let data = match self.session() {
            Some(s) => {
                let list = s.all_comments();
                let authors = pdfrust_annot::comment_authors(&list);
                CommentsData { list, authors, selected, can_edit: false, reply_to, available: true }
            }
            None => CommentsData { available: false, ..Default::default() },
        };
        let can_edit = data.available && self.annotate_denied().is_none();
        let data = Arc::new(CommentsData { can_edit, ..data });
        self.comments = Some(data.clone());
        Some(data)
    }

    /// Whether egui shows anything of the editor (or its cursor). False for
    /// a reader that does not edit: then the editor costs nothing per frame.
    pub fn active(&self) -> bool {
        self.strip
            || self.tool != Tool::None
            || self.selected.is_some()
            || self.field.is_some()
            || self.prompt
            || self.sign_prompt
            || self.message.is_some()
            || self.delete_locked.is_some()
            || self.saving
            || self.cursor != 0
            || self.gesture.is_some()
            || self.text.is_some()
            || self.context.is_some()
            || self.link_dialog.is_some()
            || self.pad.is_some()
            || self.dirty()
            || self.forms.active()
            || self.redact.is_some()
            || self.sanitize.is_some()
            || self.field.as_ref().is_some_and(|f| f.error.is_some())
    }

    /// Whether there is anything unsaved: changes in the session, changes
    /// kept from a failed save, or text typed into a field or a note and
    /// not committed yet.
    pub fn dirty(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.is_dirty()) || self.carry.is_some() || self.typing()
    }

    /// Text typed into the focused field or the open note, not in the
    /// session yet.
    pub fn typing(&self) -> bool {
        self.field.as_ref().is_some_and(|f| f.kind == FieldKind::Text && f.text != f.original)
            || self.selected.as_ref().is_some_and(|s| s.note && s.text != s.original)
            || self.text.as_ref().is_some_and(|t| t.text != t.original && !t.text.trim().is_empty())
            || self.sign_note.is_some()
    }

    /// Make `op` in the session (created on first use) and remember it for
    /// Undo, as a new step or as part of the last one (`join`).
    pub fn run(&mut self, op: Op, join: bool) -> Result<Option<Id>, String> {
        self.run_report(op, join).map(OpReport::id)
    }

    /// [`Editor::run`], with what the change reports.
    pub fn run_report(&mut self, op: Op, join: bool) -> Result<OpReport, String> {
        if self.session().is_none() {
            return Err(self.unavailable.clone().unwrap_or_else(|| "no document".into()));
        }
        let s = self.session.as_mut().expect("a session");
        if !matches!(op, Op::Annot { .. }) {
            // Signed with the author setting as it is now.
            s.set_author(&crate::annot_props::author());
        }
        let before = s.edit_count();
        let r = op.run_report(s)?;
        // (A radio button with NoToggleToOff clicked again changes nothing.)
        if s.edit_count() != before {
            self.history.push(op, join);
        }
        Ok(r)
    }

    /// The session, created on first use. `None` (and `unavailable` says
    /// why) for documents that cannot be edited.
    pub fn session(&mut self) -> Option<&mut EditSession> {
        if self.session.is_none() && self.unavailable.is_none() {
            let doc = self.doc.clone()?;
            match new_session(doc, self.password_bytes()) {
                Ok(mut s) => {
                    History::run_prelude(&self.history.prelude, &mut s);
                    self.session = Some(s)
                }
                Err(e) => {
                    log::warn!("editing unavailable: {e}");
                    self.unavailable = Some(e);
                }
            }
        }
        self.session.as_mut()
    }

    /// Whether the document has a form: looked up once (a catalog lookup).
    pub fn check_form(&mut self) -> bool {
        if !self.form_checked {
            self.form_checked = true;
            self.has_form = self.doc.as_ref().is_some_and(|d| pdfrust_annot::has_form(d));
        }
        self.has_form
    }

    /// The password the document was opened with (empty without one).
    pub fn password_bytes(&self) -> &[u8] {
        self.password.as_ref().map_or(b"", |p| p.as_str().as_bytes())
    }

    /// Why comments may not be added: the permissions of an encrypted
    /// document (opened without its owner password) or its certification.
    pub fn annotate_denied(&self) -> Option<&'static str> {
        if let Some(s) = &self.session {
            if !s.permissions().annotate {
                return Some(text::T::NoPermAnnotate.get());
            }
        } else if self.info.security.encrypted && self.info.security.owner == Some(false) && !self.info.security.annotate() {
            return Some(text::T::NoPermAnnotate.get());
        }
        if self.sigs.is_some_and(|s| !s.allows_annotations()) {
            return Some(text::T::NoCertAnnotate.get());
        }
        None
    }

    /// Why form fields may not be filled in (the document's permissions).
    pub fn fill_denied(&self) -> Option<&'static str> {
        if self.forms.fill_off() {
            return Some(crate::forms::T::XfaNoFill.get());
        }
        match &self.session {
            Some(s) if !s.permissions().fill_forms => Some(text::T::NoPermFill.get()),
            _ => None,
        }
    }

    /// Calculated fields are worked out after a change (unless turned off
    /// in the Form menu: `Op::Calculations(false)` in the prelude).
    pub fn calculations_on(&self) -> bool {
        !self.history.prelude.contains(&Op::Calculations(false))
    }

    pub fn ui_state(&self, has_text_selection: bool) -> UiState {
        UiState {
            available: self.doc.is_some() && self.unavailable.is_none(),
            dirty: self.dirty(),
            strip: self.strip,
            tool: self.tool,
            color: self.color,
            selected: self.selected.is_some(),
            saving: self.saving,
            has_text_selection,
            // Also a page tool's write over the file (`file_undo.rs`), when
            // the editor has no step of its own and nothing unsaved.
            can_undo: (self.history.can_undo() && self.session.is_some()) || (!self.dirty() && !self.history.can_undo() && self.path.as_deref().is_some_and(crate::file_undo::can_undo)),
            can_redo: self.history.can_redo() || (!self.dirty() && !self.history.can_redo() && self.path.as_deref().is_some_and(crate::file_undo::can_redo)),
            annotate_denied: self.annotate_denied(),
            has_form: self.has_form,
            form_design: self.forms.design.is_some(),
            highlight_fields: self.forms.highlight,
            highlight_required: self.forms.required,
            calculate: self.calculations_on(),
            csv_delimiter: self.forms.csv_delimiter(),
            redact_marks: self.redact_marks.as_ref().map(|m| m.iter().map(|p| p.1).sum()),
            rewriting: self.redact.as_ref().is_some_and(|d| d.running()) || self.sanitize.as_ref().is_some_and(|d| d.running()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A valid one-page PDF (200 x 100 points) with a little text.
    pub fn one_page_pdf() -> Vec<u8> {
        let content = "BT /F1 12 Tf 20 50 Td (Hello) Tj ET";
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn doc() -> Arc<Document> {
        Document::from_bytes(Arc::new(one_page_pdf())).expect("the test PDF opens")
    }

    fn note(page: usize, x: f64) -> Op {
        Op::Note { page, at: Point::new(x, 20.0), text: String::new(), color: [1.0, 0.8, 0.0] }
    }

    #[test]
    fn undo_and_redo_take_steps_back_and_make_them_again() {
        let doc = doc();
        let mut ed = Editor::new();
        ed.set_document(Some(doc.clone()), Some(PathBuf::from("a.pdf")));
        let a = ed.run(note(0, 20.0), false).unwrap().expect("an id");
        let b = ed.run(note(0, 80.0), false).unwrap().expect("an id");
        ed.run(Op::NoteText { id: a, text: "first".into() }, false).unwrap();
        // Two markups of one action are one step.
        let r = vec![Rect::new(10.0, 10.0, 60.0, 30.0)];
        ed.run(Op::Markup { page: 0, kind: Markup::Highlight, rects: r.clone(), color: [1.0, 1.0, 0.0], opacity: 1.0 }, false).unwrap();
        ed.run(Op::Markup { page: 0, kind: Markup::Underline, rects: r, color: [1.0, 0.0, 0.0], opacity: 1.0 }, true).unwrap();
        ed.run(Op::Delete { page: 0, id: b }, false).unwrap();
        let count = |ed: &Editor| ed.session.as_ref().unwrap().annotations(0).len();
        assert_eq!(count(&ed), 3, "note a and the two markups");

        // Undo the delete: note b is back, with its id.
        ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        assert_eq!(count(&ed), 4);
        assert!(ed.session.as_ref().unwrap().annotations(0).iter().any(|x| x.id == Some(b)));
        // Undo the markup step: both markups go.
        ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        assert_eq!(count(&ed), 2);
        // Redo twice: the same as before.
        ed.history.redo(ed.session.as_mut().unwrap()).unwrap();
        ed.history.redo(ed.session.as_mut().unwrap()).unwrap();
        assert_eq!(count(&ed), 3);
        assert!(!ed.history.can_redo());
        let texts: Vec<String> = ed.session.as_ref().unwrap().annotations(0).iter().map(|x| x.contents.clone()).collect();
        assert!(texts.iter().any(|t| t == "first"), "{texts:?}");

        // Everything undone: nothing unsaved.
        while ed.history.can_undo() {
            ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        }
        assert_eq!(count(&ed), 0);
        assert!(!ed.dirty());
        // A new change after undo: nothing to redo any more.
        assert!(ed.history.can_redo());
        ed.run(note(0, 50.0), false).unwrap();
        assert!(!ed.history.can_redo());
        assert!(ed.dirty());
        // A change that does not change anything is not a step.
        let steps = ed.history.undo.len();
        let missing = Op::Delete { page: 0, id: (9999, 0) };
        assert!(ed.run(missing, false).is_err());
        assert_eq!(ed.history.undo.len(), steps);
    }

    #[test]
    fn locked_annotations_are_deleted_only_when_forced() {
        use pdfrust_annot::{annot_flags, AnnotEdit};
        let doc = doc();
        let mut ed = Editor::new();
        ed.set_document(Some(doc.clone()), Some(PathBuf::from("a.pdf")));
        let a = ed.run(note(0, 20.0), false).unwrap().expect("an id");
        let lock = AnnotOp::Edit { page: 0, id: a, edits: vec![AnnotEdit::Flag { flag: annot_flags::LOCKED as u32, on: true }] };
        ed.run(Op::Annot { op: lock, author: "Ana".into() }, false).unwrap();
        // The default refuses.
        assert!(ed.run(Op::Delete { page: 0, id: a }, false).is_err());
        assert!(ed.session.as_ref().unwrap().annotation(0, a).is_some());
        // "Delete anyway": gone, and one undo step brings it back.
        ed.run(Op::DeleteLocked { page: 0, id: a }, false).unwrap();
        assert!(ed.session.as_ref().unwrap().annotation(0, a).is_none());
        ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        assert!(ed.session.as_ref().unwrap().annotation(0, a).is_some());
    }

    #[test]
    fn markups_take_their_opacity_in_one_change() {
        let doc = doc();
        let mut ed = Editor::new();
        ed.set_document(Some(doc.clone()), Some(PathBuf::from("a.pdf")));
        let r = vec![Rect::new(10.0, 10.0, 60.0, 30.0)];
        let h = ed.run(Op::Markup { page: 0, kind: Markup::Highlight, rects: r.clone(), color: [1.0, 1.0, 0.0], opacity: 0.5 }, false).unwrap().expect("an id");
        let q = ed.run(Op::Squiggly { page: 0, rects: r, color: [0.0, 0.0, 1.0], opacity: 0.25, author: "Ana".into() }, false).unwrap().expect("an id");
        let s = ed.session.as_ref().unwrap();
        assert_eq!(s.annotation(0, h).unwrap().opacity, 0.5);
        assert_eq!(s.annotation(0, q).unwrap().opacity, 0.25);
        assert_eq!(s.annotation(0, q).unwrap().author, "Ana");
        assert_eq!(ed.history.undo.len(), 2, "one step each, no separate opacity edit");
        assert!(ed.history.undo.iter().all(|step| step.len() == 1));
        // Undone and made again: the same opacity.
        ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        assert!(ed.session.as_ref().unwrap().annotation(0, q).is_none());
        ed.history.redo(ed.session.as_mut().unwrap()).unwrap();
        assert_eq!(ed.session.as_ref().unwrap().annotation(0, q).unwrap().opacity, 0.25);
    }

    #[test]
    fn annotation_tool_steps_replay_with_their_ids_and_author() {
        use pdfrust_annot::{AnnotEdit, ShapeSpec};
        let doc = doc();
        let mut ed = Editor::new();
        ed.set_document(Some(doc.clone()), Some(PathBuf::from("a.pdf")));
        let spec = ShapeSpec::rect(0, Rect::new(10.0, 10.0, 60.0, 40.0), [1.0, 0.0, 0.0]);
        let a = ed.run(Op::Annot { op: AnnotOp::Shape(spec), author: "Ana".into() }, false).unwrap().expect("an id");
        // The shape and its opacity are one step.
        let edit = AnnotOp::Edit { page: 0, id: a, edits: vec![AnnotEdit::Opacity(0.5)] };
        ed.run(Op::Annot { op: edit, author: "Ana".into() }, true).unwrap();
        let dup = AnnotOp::Duplicate { page: 0, id: a, offset: pdfrust_core::kurbo::Vec2::new(5.0, 5.0) };
        let b = ed.run(Op::Annot { op: dup, author: "Ivo".into() }, false).unwrap().expect("an id");
        let s = ed.session.as_ref().unwrap();
        assert_eq!(s.annotation(0, a).unwrap().author, "Ana");
        assert_eq!(s.annotation(0, a).unwrap().opacity, 0.5);
        // Undo the copy and redo it: the same object again.
        ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        assert!(ed.session.as_ref().unwrap().annotation(0, b).is_none());
        ed.history.redo(ed.session.as_mut().unwrap()).unwrap();
        assert!(ed.session.as_ref().unwrap().annotation(0, b).is_some());
        assert_eq!(ed.session.as_ref().unwrap().annotation(0, a).unwrap().author, "Ana", "replayed with its author");
        ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        assert!(ed.session.as_ref().unwrap().list_annotations(0).is_empty());
        assert!(!ed.dirty());
    }

    #[test]
    fn form_steps_replay_through_undo() {
        use pdfrust_annot::designer::{NewField, NewFieldKind};
        use pdfrust_annot::flatten::FlattenOptions;
        let doc = doc();
        let mut ed = Editor::new();
        ed.set_document(Some(doc.clone()), Some(PathBuf::from("a.pdf")));
        let text = NewFieldKind::Text { multiline: false, password: false, comb: false, max_len: None, file_select: false };
        let r = ed.run_report(Op::AddField(Box::new(NewField::new("ime", text, 0, [10.0, 60.0, 110.0, 80.0]))), false).unwrap();
        let OpReport::Field(f) = r else { panic!("{r:?}") };
        ed.run(Op::FieldValue { field: f, value: "Ana".into() }, false).unwrap();
        let fdf = ed.session.as_mut().unwrap().export_fdf(&pdfrust_annot::ExportOptions::default());
        ed.run(Op::ResetForm { fields: Vec::new(), exclude: false }, false).unwrap();
        let value = |ed: &mut Editor| ed.session.as_mut().unwrap().forms().fields[f].value.clone();
        assert_eq!(value(&mut ed), "");
        // The import is one step, with its report.
        let r = ed.run_report(Op::Import { format: crate::forms::DataFormat::Fdf, data: Arc::new(fdf), comments: false, row: 0 }, false).unwrap();
        assert!(matches!(&r, OpReport::Import(rep) if rep.fields_set == 1), "{r:?}");
        assert_eq!(value(&mut ed), "Ana");
        ed.run(Op::RenameField { field: f, name: "prezime".into() }, false).unwrap();
        ed.run(Op::WidgetRect { field: f, widget: 0, rect: [20.0, 60.0, 150.0, 85.0] }, false).unwrap();
        // Flattened: the field is gone; undo brings it back, moved and named.
        ed.run(Op::Flatten(FlattenOptions::fields_only()), false).unwrap();
        assert!(ed.session.as_mut().unwrap().forms().fields.is_empty());
        ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        let s = ed.session.as_mut().unwrap();
        assert_eq!(s.forms().fields[f].name, "prezime");
        assert_eq!(s.forms().fields[f].widgets[0].rect, [20.0, 60.0, 150.0, 85.0]);
        assert_eq!(value(&mut ed), "Ana");
        // Undo the rename, the move, the import: the reset value again.
        for _ in 0..3 {
            ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        }
        assert_eq!(value(&mut ed), "");
        assert_eq!(ed.session.as_mut().unwrap().forms().fields[f].name, "ime");
        // The prelude runs in every session made again (and is no step).
        ed.history.prelude.push(Op::XfaMode(pdfrust_annot::XfaSaveMode::Keep));
        ed.session = Some(ed.history.undo(doc.clone(), b"").unwrap());
        assert_eq!(value(&mut ed), "Ana", "before the reset");
        assert_eq!(ed.history.prelude.len(), 1);
        // The same file opened again keeps the prelude; another does not.
        ed.set_document(Some(doc.clone()), Some(PathBuf::from("a.pdf")));
        assert_eq!(ed.history.prelude.len(), 1);
        ed.set_document(Some(doc), Some(PathBuf::from("b.pdf")));
        assert!(ed.history.prelude.is_empty());
    }

    #[test]
    fn a_refused_value_says_why() {
        use pdfrust_annot::designer::{NewField, NewFieldKind};
        let mut ed = Editor::new();
        ed.set_document(Some(doc()), Some(PathBuf::from("a.pdf")));
        let mut spec = NewField::new("n", NewFieldKind::Combo { options: vec![("a".into(), "A".into())], editable: false }, 0, [10.0, 10.0, 90.0, 30.0]);
        spec.font_size = 10.0;
        let OpReport::Field(f) = ed.run_report(Op::AddField(Box::new(spec)), false).unwrap() else { panic!() };
        let steps = ed.history.undo.len();
        let e = ed.run(Op::FieldValue { field: f, value: "zzz".into() }, false);
        assert!(e.is_err(), "not one of the options");
        assert_eq!(ed.history.undo.len(), steps, "a refused value is no step");
    }

    #[test]
    fn typing_counts_as_unsaved() {
        let mut ed = Editor::new();
        ed.set_document(Some(doc()), Some(PathBuf::from("a.pdf")));
        assert!(!ed.dirty());
        let field = |text: &str| FieldFocus {
            field: 0,
            widget: 0,
            page: 0,
            rect: Rect::ZERO,
            kind: FieldKind::Text,
            text: text.into(),
            original: String::new(),
            multiline: false,
            password: false,
            max_len: None,
            options: Vec::new(),
            font_size: 0.0,
            focus: 0,
            values: Vec::new(),
            multi: false,
            anchor: None,
            editable: false,
            comb: false,
            file_select: false,
            error: None,
        };
        ed.field = Some(field(""));
        assert!(!ed.dirty(), "a focused field with nothing typed");
        ed.field = Some(field("Ana"));
        assert!(ed.dirty(), "the first thing typed into a field");
        ed.field = None;
        ed.selected = Some(Selected {
            page: 0,
            id: (7, 0),
            rect: Rect::ZERO,
            note: true,
            comment: false,
            author: String::new(),
            text: "x".into(),
            original: String::new(),
            focus: 0,
        });
        assert!(ed.dirty(), "a note being written");
    }

    #[test]
    fn changes_of_a_failed_save_and_their_message_outlive_reopening() {
        let doc = doc();
        let mut ed = Editor::new();
        let path = PathBuf::from("a.pdf");
        ed.set_document(Some(doc.clone()), Some(path.clone()));
        ed.run(note(0, 20.0), false).unwrap();
        // The save could not replace the file: changes kept, document let go.
        ed.carry = ed.session.take().map(EditSession::into_changes);
        ed.carry_path = Some(path.clone());
        ed.message = Some(("Save failed".into(), "still open".into()));
        // Opening it again: first nothing is shown...
        ed.set_document(None, None);
        assert!(ed.carry.is_some() && ed.message.is_some() && ed.dirty());
        // ...then the file.
        ed.set_document(Some(doc.clone()), Some(path.clone()));
        assert!(ed.carry.is_some(), "kept until put onto the document");
        assert_eq!(ed.carry_path.as_deref(), Some(path.as_path()));
        assert!(ed.message.is_some(), "the message stays to be read");
        assert!(ed.history.can_undo(), "the undo steps stay too");
        let s = EditSession::rebase(doc.clone(), ed.carry.take().unwrap()).unwrap();
        assert_eq!(s.annotations(0).len(), 1);
        // Without kept changes a new document forgets the message.
        ed.carry_path = None;
        ed.set_document(Some(doc), Some(PathBuf::from("b.pdf")));
        assert!(ed.message.is_none() && !ed.history.can_undo());
    }
}
