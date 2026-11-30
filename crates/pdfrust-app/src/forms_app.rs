//! The form features wired into the application: push buttons and their
//! actions, data import and export, flattening, resetting, XFA, the
//! highlights over the fields, the notices, and the form designer's
//! pointer, keys and operations (through the editor's undo steps). A child
//! of `edit_app` (declared there), like `annot_app.rs`; the decisions are
//! pure functions in `forms.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pdfrust_annot::actions::FormAction;
use pdfrust_annot::{XfaKind, XfaSaveMode};
use pdfrust_core::kurbo::{Point, Rect};
use pdfrust_scene::{Action, Dest};

use super::super::{file_name, App, AppEvent};
use super::EditEvent;
use crate::edit::{text, Op, OpReport};
use crate::forms::{self, DataFormat, DesignDrag, DesignTool, Designer, FormCmd, FormDialog, PropsEdit, T};
use crate::l10n::Text;
use crate::overlay::Quad;

/// What a file dialog of the forms picks.
#[derive(Debug, Clone, PartialEq)]
pub enum FormPick {
    Export(DataFormat),
    Import,
    ExportComments(DataFormat),
    ImportComments,
    /// Where to save a SubmitForm's data.
    SubmitSave,
    /// The file for an ImportData action.
    ImportData,
    /// The file name of a file-select field (its index).
    Browse(usize),
}

/// A press this close (logical pixels) to a handle grabs it.
const HANDLE_PX: f64 = 6.0;
/// A drag shorter than this (logical pixels) is a click.
const CLICK_PX: f64 = 4.0;

fn premul(c: [f32; 4]) -> [f32; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

impl App {
    // ------------------------------------------------------------- basics

    /// Page-space length of `px` logical pixels at the current zoom.
    fn forms_tol(&self, px: f64) -> f64 {
        self.vp.logical(px) / self.vp.zoom().max(1e-6)
    }

    /// The point of window position `c` in page `page`'s space (also
    /// outside the page).
    fn forms_point_on(&self, c: Point, page: usize) -> Option<Point> {
        let layout = self.vp.layout()?;
        if page >= layout.page_count() {
            return None;
        }
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let d = self.vp.screen_to_doc(Point::new(c.x - ox, c.y - oy));
        let pr = layout.page_rect(page);
        let inner = self.rotation.inner_size(pr.size());
        Some(self.rotation.unmap_point(inner, Point::new(d.x - pr.x0, d.y - pr.y0)))
    }

    fn forms_message(&mut self, title: &str, body: String) {
        self.edit.message = Some((title.to_owned(), body));
        self.ui_changed();
    }

    /// Make `op` (a new undo step, or part of the last with `join`). On a
    /// failure the session is made again from the steps (a step may have
    /// changed part of it) and the message says why.
    fn forms_run(&mut self, op: Op, join: bool) -> Option<OpReport> {
        match self.edit.run_report(op, join) {
            Ok(r) => Some(r),
            Err(e) => {
                log::warn!("forms: {e}");
                if let Some(doc) = self.edit.doc.clone() {
                    let pw = self.edit.password.as_ref().map(|p| p.duplicate());
                    match self.edit.history.rebuild_all(doc, pw.as_ref().map_or(b"", |p| p.as_str().as_bytes())) {
                        Ok(s) => self.edit.session = Some(s),
                        Err(e) => log::warn!("forms: {e}"),
                    }
                }
                self.forms_message(text::T::CannotEdit.get(), e);
                None
            }
        }
    }

    /// The widgets as the overlays and the designer see them (made again
    /// after a change).
    fn forms_boxes(&mut self) -> Arc<Vec<forms::FieldBox>> {
        if let Some(b) = &self.edit.forms.boxes {
            return b.clone();
        }
        let b = Arc::new(self.edit.session().map(forms::field_boxes).unwrap_or_default());
        self.edit.forms.boxes = Some(b.clone());
        b
    }

    // ------------------------------------------------------------- hooks

    /// A document is shown: whether it has a form, XFA, a report waiting
    /// for it (a redaction or sanitizing opened it).
    pub(super) fn forms_document_shown(&mut self, doc: &pdfrust_scene::Document) {
        // The highlights stay on from the document before.
        if self.edit.check_form() && self.edit.forms.overlays() {
            self.forms_boxes();
        }
        if let Some(p) = self.edit.path.clone() {
            if let Some((title, lines)) = crate::redact_ui::take_report(&p) {
                self.edit.forms.dialog = Some(FormDialog::Report { title, lines });
            }
        }
        if !self.forms_has_xfa(doc) {
            return;
        }
        let Some(s) = self.edit.session() else { return };
        let kind = s.xfa_info().kind;
        self.edit.forms.xfa = Some(kind);
        log::info!("forms: XFA {kind:?}");
        if kind == XfaKind::Dynamic {
            self.edit.forms.notice = Some(T::XfaDynamic.get().into());
        }
        if let Some(m) = self.edit.path.as_ref().and_then(|p| self.edit.forms.xfa_memory.get(p)).copied() {
            self.edit.forms.xfa_answer = Some(m);
        }
        self.edit.forms.touch();
        self.ui_changed();
    }

    /// `/AcroForm /XFA` (a catalog lookup).
    fn forms_has_xfa(&self, doc: &pdfrust_scene::Document) -> bool {
        use hayro::hayro_syntax::object::Dict;
        let xref = doc.raw_pdf().xref();
        xref.get::<Dict<'_>>(xref.root_id())
            .and_then(|c| c.get::<Dict<'_>>(b"AcroForm"))
            .is_some_and(|af| af.contains_key(b"XFA"))
    }

    /// The session changed: what the overlays, the menus and the designer
    /// read is read again.
    pub(super) fn forms_changed(&mut self) {
        self.edit.forms.boxes = None;
        self.edit.redact_marks = None;
        if self.edit.forms.overlays() {
            self.forms_boxes();
        }
        // The designer's other selected widgets: still there?
        let also = self.edit.forms.design.as_ref().map(|d| d.also.clone()).unwrap_or_default();
        if !also.is_empty() {
            let keep: Vec<(usize, usize)> =
                also.into_iter().filter(|&(f, w)| self.edit.session().is_some_and(|s| s.forms().fields.get(f).is_some_and(|x| x.widgets.len() > w))).collect();
            if let Some(d) = self.edit.forms.design.as_mut() {
                d.also = keep;
            }
        }
        // The designer's selection: still there?
        let sel = self.edit.forms.design.as_ref().and_then(|d| d.selected);
        if let Some((f, w)) = sel {
            let field = self.edit.session().and_then(|s| s.forms().fields.get(f).filter(|x| x.widgets.len() > w).cloned());
            if let Some(d) = self.edit.forms.design.as_mut() {
                match field {
                    Some(fl) => {
                        if d.props.as_ref().is_none_or(|p| p.field != f || p.original_name != fl.name) {
                            d.props = Some(PropsEdit::of(f, w, &fl));
                        }
                    }
                    None => {
                        d.selected = None;
                        d.props = None;
                    }
                }
            }
        }
        self.edit.forms.touch();
    }

    /// The widget under `p` a click acts on: an editable one or a push
    /// button (not a read-only one), the topmost.
    pub(super) fn forms_hit(&mut self, page: usize, p: Point) -> Option<(usize, usize)> {
        self.edit.session()?.interactive_widget_at(page, p)
    }

    /// The first time a field is used: the scripts the form has that are
    /// not run (a notice once).
    pub(super) fn forms_check_scripts(&mut self) {
        if self.edit.forms.scripts_checked {
            return;
        }
        self.edit.forms.scripts_checked = true;
        let Some(s) = self.edit.session() else { return };
        let list = s.unsupported_scripts();
        if !list.is_empty() {
            let mut names: Vec<String> = list.iter().map(|u| format!("{} ({:?})", u.name, u.trigger)).collect();
            names.dedup();
            self.edit.forms.scripts_notice = Some(names);
            self.edit.forms.touch();
            self.ui_changed();
        }
    }

    /// Required fields that are empty: a notice before saving or printing
    /// (it does not stop either).
    pub(super) fn forms_required_notice(&mut self) {
        if !self.edit.has_form || self.edit.session.is_none() {
            return;
        }
        let Some(s) = self.edit.session.as_mut() else { return };
        let empty = s.unfilled_required();
        if empty.is_empty() {
            return;
        }
        let names: Vec<String> = empty.iter().filter_map(|&f| s.forms().fields.get(f).map(|x| x.tooltip.clone().unwrap_or_else(|| x.name.clone()))).collect();
        let mut list: Vec<&str> = names.iter().take(6).map(String::as_str).collect();
        if names.len() > 6 {
            list.push("…");
        }
        self.edit.forms.notice = Some(T::RequiredNotice.fill(&[&list.join(", ")]));
        self.edit.forms.touch();
        self.ui_changed();
    }

    /// Before the print dialog opens.
    pub(in crate::app) fn forms_before_print(&mut self) {
        self.edit_finish_typing();
        self.forms_required_notice();
    }

    /// Open the print dialog, from wherever it is asked for (menu, toolbar,
    /// Ctrl+P, the page's menu): the required-fields notice first.
    pub(in crate::app) fn request_print(&mut self) {
        self.forms_before_print();
        self.printing.open_dialog();
        self.ui_changed();
    }

    /// "Calculate fields automatically": kept in the history's prelude (as
    /// the XFA answer is), so Undo and every session made again keep it.
    fn forms_set_calculations(&mut self, on: bool) {
        let h = &mut self.edit.history;
        h.prelude = forms::with_calculations(std::mem::take(&mut h.prelude), on);
        if let Some(s) = self.edit.session.as_mut() {
            s.set_calculations_enabled(on);
        }
        log::info!("forms: calculations {}", if on { "on" } else { "off" });
        self.edit.forms.touch();
    }

    /// Before a save: the XFA question (once per document). Returns whether
    /// the save waits for the answer.
    pub(super) fn forms_before_save(&mut self, target: &Option<PathBuf>) -> bool {
        if self.edit.forms.xfa != Some(XfaKind::Static) || !self.edit.session.as_ref().is_some_and(|s| s.is_dirty()) {
            return false;
        }
        match self.edit.forms.xfa_answer {
            Some(m) => {
                self.forms_xfa_mode(m);
                false
            }
            None => {
                self.edit.forms.xfa_save = Some(target.clone());
                self.edit.forms.dialog = Some(FormDialog::Xfa);
                self.edit.forms.touch();
                self.ui_changed();
                true
            }
        }
    }

    /// Use `m` for this document's XFA data (in the session and whenever it
    /// is made again).
    fn forms_xfa_mode(&mut self, m: XfaSaveMode) {
        let op = Op::XfaMode(m);
        if self.edit.history.prelude.contains(&op) {
            return;
        }
        self.edit.history.prelude.retain(|o| !matches!(o, Op::XfaMode(_)));
        self.edit.history.prelude.push(op.clone());
        if let Some(s) = self.edit.session.as_mut() {
            if let Err(e) = op.run_report(s) {
                log::warn!("forms: XFA: {e}");
            }
        }
        if m == XfaSaveMode::Remove {
            self.edit_apply();
        }
    }

    // ------------------------------------------------------------- buttons

    /// A click on a push button: its actions. A reset asks first; what
    /// leaves the form goes to the user.
    pub(super) fn forms_press_button(&mut self, field: usize, widget: usize) {
        let Some(s) = self.edit.session() else { return };
        let actions = s.button_actions(field, widget);
        log::info!("forms: button {field}: {actions:?}");
        if actions.is_empty() {
            return;
        }
        if actions.iter().any(|a| matches!(a, FormAction::ResetForm { .. })) {
            self.edit.forms.dialog = Some(FormDialog::Reset { button: Some((field, widget)) });
            self.edit.forms.touch();
            self.ui_changed();
            return;
        }
        self.forms_do_press(field, widget, actions);
    }

    fn forms_do_press(&mut self, field: usize, widget: usize, actions: Vec<FormAction>) {
        let performs = actions.iter().any(|a| !a.is_request());
        let requests = if performs {
            if !self.edit_may_change() {
                return;
            }
            match self.forms_run(Op::PressButton { field, widget }, false) {
                Some(OpReport::Press(o)) => {
                    self.edit_apply();
                    o.requests
                }
                _ => return,
            }
        } else {
            actions
        };
        self.forms_requests(requests);
    }

    /// What a button asks for beyond the form: a SubmitForm or ImportData
    /// dialog of its own; the others as link actions (their confirmations
    /// and "not run" notices).
    fn forms_requests(&mut self, reqs: Vec<FormAction>) {
        if reqs.is_empty() {
            return;
        }
        if let Some(FormAction::SubmitForm(r)) = reqs.iter().find(|a| matches!(a, FormAction::SubmitForm(_))) {
            self.edit.forms.dialog = Some(FormDialog::Submit(r.clone()));
        } else if let Some(FormAction::ImportData { file }) = reqs.iter().find(|a| matches!(a, FormAction::ImportData { .. })) {
            self.edit.forms.dialog = Some(FormDialog::ImportData { file: file.clone() });
        } else {
            let mut chain = Vec::new();
            for a in &reqs {
                match a {
                    FormAction::GoTo { page: Some(p), .. } => {
                        self.go_to_dest(Dest { page: *p, at: None, has_x: false }, true);
                        self.ui_changed();
                        return;
                    }
                    FormAction::GoTo { page: None, named: Some(n) } => {
                        if let Some(v) = self.extras.document().and_then(|d| d.named_destination(n)) {
                            self.extras_go_to_view(v, true);
                            return;
                        }
                    }
                    FormAction::Named(n) => chain.push(Action::Named { name: n.clone(), page: None }),
                    FormAction::Uri(u) => chain.push(Action::Uri { uri: u.clone(), raw: u.clone(), is_map: false }),
                    FormAction::GoToRemote { file, .. } => chain.push(Action::GoToR {
                        file: Some(pdfrust_scene::FileSpec { name: file.clone(), ..Default::default() }),
                        dest: None,
                        new_window: None,
                    }),
                    FormAction::Launch { file } => chain.push(Action::Launch {
                        file: Some(pdfrust_scene::FileSpec { name: file.clone(), ..Default::default() }),
                        windows: None,
                        new_window: None,
                    }),
                    FormAction::JavaScript(js) => chain.push(Action::JavaScript { script: js.clone() }),
                    FormAction::Other(k) => chain.push(Action::Other(k.clone())),
                    _ => {}
                }
            }
            if !chain.is_empty() {
                self.extras_run(&chain);
            }
        }
        self.edit.forms.touch();
        self.ui_changed();
    }

    // ------------------------------------------------------------- commands

    pub(super) fn forms_action(&mut self, c: FormCmd) {
        self.edit.forms.touch();
        match c {
            FormCmd::ToggleHighlight => {
                self.edit.forms.highlight = !self.edit.forms.highlight;
                self.forms_boxes();
                self.request_redraw();
            }
            FormCmd::ToggleRequired => {
                self.edit.forms.required = !self.edit.forms.required;
                self.edit.forms.boxes = None;
                self.forms_boxes();
                self.request_redraw();
            }
            FormCmd::DismissScripts => self.edit.forms.scripts_notice = None,
            FormCmd::DismissNotice => self.edit.forms.notice = None,
            FormCmd::Export(f) => self.forms_dialog(FormPick::Export(f), true),
            FormCmd::Import => self.forms_dialog(FormPick::Import, false),
            FormCmd::ExportComments(f) => self.forms_dialog(FormPick::ExportComments(f), true),
            FormCmd::ImportComments => self.forms_dialog(FormPick::ImportComments, false),
            FormCmd::OpenFlatten => {
                if self.edit.session().is_some() {
                    self.edit.forms.dialog = Some(FormDialog::Flatten(Default::default()));
                } else {
                    self.edit_unavailable();
                }
            }
            FormCmd::Flatten => {
                let count = self.vp.page_count();
                let opts = match &self.edit.forms.dialog {
                    Some(FormDialog::Flatten(d)) => d.options(count),
                    _ => return,
                };
                let Ok(opts) = opts else { return };
                self.edit.forms.dialog = None;
                if !self.edit_may_change() {
                    return;
                }
                self.edit_finish_typing();
                if let Some(OpReport::Flatten(r)) = self.forms_run(Op::Flatten(opts), false) {
                    self.edit_apply();
                    self.edit.forms.dialog = Some(FormDialog::Report { title: T::FlattenedTitle.get().into(), lines: forms::flatten_report_lines(&r) });
                }
            }
            FormCmd::OpenReset => self.edit.forms.dialog = Some(FormDialog::Reset { button: None }),
            FormCmd::Reset(yes) => {
                let button = match self.edit.forms.dialog.take() {
                    Some(FormDialog::Reset { button }) => button,
                    _ => None,
                };
                if yes {
                    self.edit_finish_typing();
                    match button {
                        Some((f, w)) => {
                            let actions = self.edit.session().map(|s| s.button_actions(f, w)).unwrap_or_default();
                            self.forms_do_press(f, w, actions);
                        }
                        None => {
                            if self.edit_may_change() && self.forms_run(Op::ResetForm { fields: Vec::new(), exclude: false }, false).is_some() {
                                self.edit_apply();
                            }
                        }
                    }
                }
            }
            FormCmd::CloseDialog => self.edit.forms.dialog = None,
            FormCmd::SubmitSave => self.forms_dialog(FormPick::SubmitSave, true),
            FormCmd::ImportDataChoose => self.forms_dialog(FormPick::ImportData, false),
            FormCmd::Xfa(answer) => {
                self.edit.forms.dialog = None;
                let target = self.edit.forms.xfa_save.take();
                match answer {
                    Some(m) => {
                        self.edit.forms.xfa_answer = Some(m);
                        if let Some(p) = self.edit.path.clone() {
                            self.edit.forms.xfa_memory.insert(p, m);
                        }
                        self.forms_xfa_mode(m);
                        if let Some(t) = target {
                            self.edit_save(t);
                        }
                    }
                    None => self.edit.pending = None,
                }
            }
            FormCmd::BrowseFile(f) => self.forms_dialog(FormPick::Browse(f), false),
            FormCmd::CsvRow(row) => {
                if let Some(FormDialog::CsvRow { data, .. }) = self.edit.forms.dialog.take() {
                    self.forms_import(DataFormat::Csv, data, false, row);
                }
            }
            FormCmd::ToggleCalculations => self.forms_set_calculations(!self.edit.calculations_on()),
            FormCmd::CsvDelimiter(c) => self.edit.forms.csv = Some(c),
            FormCmd::ToggleDesign => self.forms_toggle_design(),
            FormCmd::DesignTool(t) => {
                if let Some(d) = self.edit.forms.design.as_mut() {
                    d.tool = t;
                    d.drag = None;
                    if t != DesignTool::Radio {
                        d.radio_group = None;
                    }
                    if t != DesignTool::TabOrder {
                        d.tab.clear();
                        d.tab_page = None;
                    }
                }
            }
            FormCmd::DesignDelete => self.forms_design_delete(),
            FormCmd::DesignDuplicate => self.forms_design_duplicate(),
            FormCmd::DesignCopyToPages => self.forms_design_copy(),
            FormCmd::DesignApply => self.forms_design_apply(),
            FormCmd::DesignAlign(a) => self.forms_design_align(a),
            FormCmd::DesignTabDone => {
                let (page, order) = match self.edit.forms.design.as_mut() {
                    Some(d) => (d.tab_page.take(), std::mem::take(&mut d.tab)),
                    None => return,
                };
                if let (Some(page), false) = (page, order.is_empty()) {
                    if self.edit_may_change() && self.forms_run(Op::TabOrder { page, order }, false).is_some() {
                        self.edit_apply();
                    }
                }
            }
            FormCmd::DesignTabClear => {
                if let Some(d) = self.edit.forms.design.as_mut() {
                    d.tab.clear();
                    d.tab_page = None;
                }
            }
            FormCmd::DesignOrder { rows } => {
                if !self.edit_may_change() {
                    return;
                }
                let boxes = self.forms_boxes();
                let mut pages: Vec<usize> = boxes.iter().map(|b| b.page).collect();
                pages.sort_unstable();
                pages.dedup();
                let mut join = false;
                for page in pages {
                    let on: Vec<&forms::FieldBox> = boxes.iter().filter(|b| b.page == page).collect();
                    let order = forms::order_by(&on, rows);
                    if self.forms_run(Op::TabOrder { page, order }, join).is_none() {
                        break;
                    }
                    join = true;
                }
                self.edit_apply();
            }
        }
        self.ui_changed();
    }

    /// A file dialog of the forms, on its own thread (modal to the window).
    fn forms_dialog(&mut self, what: FormPick, save: bool) {
        if self.dialog_open || self.edit.doc.is_none() {
            return;
        }
        self.edit_finish_typing();
        let path = self.edit.path.clone().unwrap_or_default();
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "form".into());
        let dir = path.parent().map(Path::to_path_buf);
        let (title, filters, name): (&str, Vec<(&str, &[&str])>, String) = match &what {
            FormPick::Export(f) => (T::ExportTitle.get(), vec![filter(*f)], format!("{stem}.{}", f.ext())),
            FormPick::ExportComments(f) => (T::ExportCommentsTitle.get(), vec![filter(*f)], format!("{stem}-comments.{}", f.ext())),
            FormPick::Import | FormPick::ImportData => (
                T::ImportTitle.get(),
                vec![(T::DataFiles.get(), &["fdf", "xfdf", "xml", "csv", "tsv", "txt"]), (T::AllFiles.get(), &["*"])],
                String::new(),
            ),
            FormPick::ImportComments => (T::ImportCommentsTitle.get(), vec![(T::DataFiles.get(), &["fdf", "xfdf", "xml"]), (T::AllFiles.get(), &["*"])], String::new()),
            FormPick::SubmitSave => {
                let ext = match &self.edit.forms.dialog {
                    Some(FormDialog::Submit(r)) => forms::submit_ext(r.format),
                    _ => "fdf",
                };
                (T::SubmitSaveTitle.get(), vec![(T::AllFiles.get(), &["*"])], format!("{stem}-data.{ext}"))
            }
            FormPick::Browse(_) => (T::BrowseTip.get(), vec![(T::AllFiles.get(), &["*"])], String::new()),
        };
        let mut d = rfd::FileDialog::new().set_title(title);
        for (n, e) in filters {
            d = d.add_filter(n, e);
        }
        if !name.is_empty() {
            d = d.set_file_name(name);
        }
        if let Some(dir) = dir.filter(|_| !matches!(what, FormPick::Browse(_))) {
            d = d.set_directory(dir);
        }
        if let Some(g) = &self.gfx {
            d = d.set_parent(&*g.window);
        }
        self.dialog_open = true;
        let tab = self.tabs_shown_id();
        self.tabs_save_dialog(Some(tab));
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new().name("pdfrust-dialog".into()).spawn(move || {
            let path = if save { d.save_file() } else { d.pick_file() };
            let _ = proxy.send_event(AppEvent::Edit(Box::new(EditEvent::FormPicked { what, path, tab })));
        });
        if spawned.is_err() {
            self.dialog_open = false;
            self.tabs_save_dialog(None);
        }
    }

    /// A file dialog of the forms closed.
    pub(super) fn forms_picked(&mut self, what: FormPick, path: Option<PathBuf>, tab: u64) {
        self.dialog_open = false;
        self.tabs_save_dialog(None);
        let Some(path) = path else { return };
        if !self.tabs_show_id(tab) {
            return;
        }
        match what {
            FormPick::Export(f) | FormPick::ExportComments(f) => {
                let comments = matches!(what, FormPick::ExportComments(_));
                let path = if path.extension().is_none() { path.with_extension(f.ext()) } else { path };
                let opts = pdfrust_annot::ExportOptions {
                    fields: !comments,
                    annotations: comments,
                    file_name: self.edit.path.as_deref().map(file_name),
                    ..Default::default()
                };
                let delimiter = self.edit.forms.csv_delimiter();
                let Some(s) = self.edit.session() else {
                    self.edit_unavailable();
                    return;
                };
                let bytes = match f {
                    DataFormat::Fdf => s.export_fdf(&opts),
                    DataFormat::Xfdf => s.export_xfdf(&opts).into_bytes(),
                    DataFormat::Csv => s.export_csv(&opts, delimiter).into_bytes(),
                };
                self.forms_write(&path, &bytes);
            }
            FormPick::Import | FormPick::ImportData => self.forms_import_file(&path, false),
            FormPick::ImportComments => self.forms_import_file(&path, true),
            FormPick::SubmitSave => {
                let Some(FormDialog::Submit(req)) = self.edit.forms.dialog.clone() else { return };
                let Some(s) = self.edit.session() else { return };
                match s.submit_payload(&req) {
                    Ok((bytes, mime)) => {
                        log::info!("forms: submit data ({mime}, {} bytes) saved instead of sent", bytes.len());
                        self.edit.forms.dialog = None;
                        self.forms_write(&path, &bytes);
                    }
                    Err(e) => self.forms_message(T::ExportFailed.get(), e),
                }
            }
            FormPick::Browse(field) => {
                // The file's name only: the file is never read.
                let name = path.display().to_string();
                match &mut self.edit.field {
                    Some(f) if f.field == field => {
                        f.text = name;
                        f.focus = 4;
                        f.error = None;
                    }
                    _ => {
                        if self.edit_may_change() {
                            match self.edit.run(Op::FieldValue { field, value: name }, false) {
                                Ok(_) => self.edit_apply(),
                                Err(e) => self.forms_message(text::T::CannotEdit.get(), e),
                            }
                        }
                    }
                }
            }
        }
        self.edit.forms.touch();
        self.ui_changed();
    }

    fn forms_write(&mut self, path: &Path, bytes: &[u8]) {
        let tmp = path.with_extension("pdfrust-writing");
        let r = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path));
        match r {
            Ok(()) => {
                self.edit.forms.dialog = Some(FormDialog::Report { title: T::ExportedTitle.get().into(), lines: vec![T::Exported.fill(&[&file_name(path)])] });
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                self.forms_message(T::ExportFailed.get(), T::ExportFailed.fill(&[&e]));
            }
        }
    }

    fn forms_import_file(&mut self, path: &Path, comments: bool) {
        let data = match std::fs::metadata(path).map(|m| m.len()) {
            Ok(n) if n > pdfrust_annot::fdf::MAX_FDF as u64 => Err(std::io::Error::other("too large")),
            _ => std::fs::read(path),
        };
        let data = match data {
            Ok(d) => Arc::new(d),
            Err(e) => {
                self.forms_message(T::ImportFailed.get(), T::ReadFailed.fill(&[&e]));
                return;
            }
        };
        let Some(format) = DataFormat::detect(&data) else {
            self.forms_message(T::ImportFailed.get(), T::UnknownFormat.get().into());
            return;
        };
        if comments && format == DataFormat::Csv {
            self.forms_message(T::ImportFailed.get(), T::CommentsCsv.get().into());
            return;
        }
        if format == DataFormat::Csv {
            let rows = pdfrust_annot::exchange::parse_csv(&String::from_utf8_lossy(&data), None).map(|r| r.len().saturating_sub(1)).unwrap_or(0);
            if rows > 1 {
                self.edit.forms.dialog = Some(FormDialog::CsvRow { data, rows, row: 0 });
                return;
            }
        }
        self.forms_import(format, data, comments, 0);
    }

    /// Import data (one undo step) and show what it did.
    fn forms_import(&mut self, format: DataFormat, data: Arc<Vec<u8>>, comments: bool, row: usize) {
        self.edit.forms.dialog = None;
        if !self.edit_may_change() {
            return;
        }
        if let Some(OpReport::Import(r)) = self.forms_run(Op::Import { format, data, comments, row }, false) {
            self.edit_apply();
            self.edit.forms.dialog = Some(FormDialog::Report { title: T::ImportedTitle.get().into(), lines: forms::import_report_lines(&r) });
        }
    }

    // ------------------------------------------------------------- overlays

    /// Highlights of the fields and the designer's outlines and handles.
    /// "Go to field" of the signature panel (`sig_panel::take_goto`): the
    /// field's rectangle scrolled into view (a margin above and left of
    /// it) and outlined for a moment.
    pub(in crate::app) fn forms_sig_goto(&mut self) {
        let Some((page, rect)) = crate::sig_panel::take_goto() else { return };
        let Some(r) = self.edit.session().and_then(|s| s.page(page).map(|g| g.user_rect_to_page(rect))) else { return };
        let at = forms::goto_point(r, self.vp.logical(48.0) / self.vp.zoom().max(1e-6));
        self.go_to_dest(Dest { page, at: Some(at), has_x: true }, true);
        let flash = forms::FLASH;
        self.edit.forms.flash = Some((page, r, std::time::Instant::now() + flash));
        // A frame after it ends takes the outline away.
        self.egui_ctx.request_repaint_after(flash + std::time::Duration::from_millis(30));
        self.request_redraw();
    }

    pub(super) fn forms_quads(&self, out: &mut Vec<Quad>) {
        let f = &self.edit.forms;
        // The field "Go to field" showed, outlined for a moment.
        if let Some((page, r, _)) = f.flash.filter(|x| std::time::Instant::now() < x.2) {
            if let Some(px) = self.edit_rect_px(page, r) {
                let t = 2.5 * self.vp.logical(1.0);
                let px = [px[0] - 3.0 * t, px[1] - 3.0 * t, px[2] + 3.0 * t, px[3] + 3.0 * t];
                for side in [[px[0], px[1], px[2], px[1] + t], [px[0], px[3] - t, px[2], px[3]], [px[0], px[1], px[0] + t, px[3]], [px[2] - t, px[1], px[2], px[3]]] {
                    out.push(Quad { rect: side.map(|v| v as f32), color: premul([0.95, 0.55, 0.05, 1.0]), radius: 0.0 });
                }
            }
        }
        if !f.overlays() {
            return;
        }
        let Some(boxes) = &f.boxes else { return };
        let (ox, oy) = (self.viewport_origin.0 as f64, self.viewport_origin.1 as f64);
        let (w, h) = (self.viewport_size.0 as f64, self.viewport_size.1 as f64);
        let clip = |r: [f64; 4]| -> Option<[f32; 4]> {
            let r = [r[0].max(ox), r[1].max(oy), r[2].min(ox + w), r[3].min(oy + h)];
            (r[2] - r[0] >= 0.5 && r[3] - r[1] >= 0.5).then(|| r.map(|v| v as f32))
        };
        let t = self.vp.logical(1.0);
        let outline = |out: &mut Vec<Quad>, r: [f64; 4], width: f64, color: [f32; 4]| {
            for side in [[r[0], r[1], r[2], r[1] + width], [r[0], r[3] - width, r[2], r[3]], [r[0], r[1], r[0] + width, r[3]], [r[2] - width, r[1], r[2], r[3]]] {
                if let Some(q) = clip(side) {
                    out.push(Quad { rect: q, color, radius: 0.0 });
                }
            }
        };
        let design = f.design.as_ref();
        // Only pages in view.
        let (first, last) = self.forms_pages_in_view();
        for b in boxes.iter().filter(|b| b.page >= first && b.page <= last) {
            let Some(r) = self.edit_rect_px(b.page, b.rect) else { continue };
            if r[2] < ox || r[0] > ox + w || r[3] < oy || r[1] > oy + h {
                continue;
            }
            if let Some(d) = design {
                let sel = d.is_selected((b.field, b.widget));
                let in_tab = d.tab.contains(&(b.field, b.widget));
                let color = if sel || in_tab { premul([0.15, 0.45, 0.95, 1.0]) } else { premul([0.25, 0.45, 0.85, 0.8]) };
                if let Some(q) = clip(r) {
                    out.push(Quad { rect: q, color: premul([0.35, 0.6, 1.0, if b.hidden { 0.05 } else { 0.12 }]), radius: 0.0 });
                }
                outline(out, r, if sel { 2.0 * t } else { t }, color);
                continue;
            }
            if f.highlight && b.fillable {
                if let Some(q) = clip(r) {
                    out.push(Quad { rect: q, color: premul([0.55, 0.7, 1.0, 0.28]), radius: 0.0 });
                }
            }
            if f.required && b.required_empty {
                outline(out, [r[0] - t, r[1] - t, r[2] + t, r[3] + t], 2.0 * t, premul([0.9, 0.15, 0.1, 1.0]));
            }
        }
        // The designer's selection handles and drag previews.
        let Some(d) = design else { return };
        let tol = self.forms_tol(SNAP_PX);
        let preview: Vec<(usize, Rect)> = match &d.drag {
            Some(DesignDrag::Create { page, from, to }) => vec![(*page, Rect::from_points(*from, *to))],
            Some(DesignDrag::Move { page, field, widget, start, from, to }) => {
                let moved = *start + (*to - *from);
                vec![(*page, moved + design_snap(boxes, *page, moved, &[(*field, *widget)], tol))]
            }
            Some(DesignDrag::Resize { page, start, handle, to, .. }) => vec![(*page, forms::resize(*start, *handle, *to, 4.0))],
            Some(DesignDrag::Marquee { page, from, to, .. }) => vec![(*page, Rect::from_points(*from, *to))],
            Some(DesignDrag::Group { page, start, from, to }) => {
                let v = group_offset(boxes, *page, start, *to - *from, tol);
                start.iter().map(|(_, r)| (*page, *r + v)).collect()
            }
            None => Vec::new(),
        };
        if !preview.is_empty() {
            for (page, r) in preview {
                if let Some(px) = self.edit_rect_px(page, r) {
                    outline(out, px, 1.5 * t, premul([0.15, 0.45, 0.95, 1.0]));
                }
            }
            return;
        }
        if let Some(b) = d.selected.filter(|_| !d.several()).and_then(|s| boxes.iter().find(|b| (b.field, b.widget) == s)) {
            let hs = 3.5 * t;
            for hp in forms::handles(b.rect) {
                if let Some(px) = self.edit_rect_px(b.page, Rect::from_points(hp, hp)) {
                    let r = [px[0] - hs, px[1] - hs, px[0] + hs, px[1] + hs];
                    if let Some(q) = clip(r) {
                        out.push(Quad { rect: q, color: [1.0, 1.0, 1.0, 1.0], radius: 1.0 });
                    }
                    outline(out, r, t, premul([0.15, 0.45, 0.95, 1.0]));
                }
            }
        }
    }

    /// The pages in view (first, last); everything without a layout.
    fn forms_pages_in_view(&self) -> (usize, usize) {
        let Some(layout) = self.vp.layout() else { return (0, usize::MAX) };
        let view = self.vp.view_state(self.viewport_origin, super::super::now_secs(self.epoch));
        let mut it = super::super::visible_pages(layout, &view);
        let first = it.next().map_or(0, |p| p as usize);
        let last = it.last().map_or(first, |p| p as usize);
        (first.saturating_sub(1), last + 1)
    }

    /// The designer's widgets in view, for their names (egui points).
    pub(super) fn forms_design_boxes(&self, ppp: f32) -> Vec<crate::forms_ui::DesignBox> {
        let (Some(d), Some(boxes)) = (&self.edit.forms.design, &self.edit.forms.boxes) else { return Vec::new() };
        let (first, last) = self.forms_pages_in_view();
        boxes
            .iter()
            .filter(|b| b.page >= first && b.page <= last)
            .filter_map(|b| {
                let rect = self.edit_rect_points(b.page, b.rect, ppp)?;
                Some(crate::forms_ui::DesignBox {
                    rect,
                    name: b.name.clone(),
                    selected: d.is_selected((b.field, b.widget)),
                    order: d.tab.iter().position(|x| *x == (b.field, b.widget)),
                })
            })
            .collect()
    }

    // ------------------------------------------------------------- designer

    fn forms_toggle_design(&mut self) {
        if self.edit.forms.design.take().is_some() {
            self.edit.forms.boxes = None;
            if self.edit.forms.overlays() {
                self.forms_boxes();
            }
            self.request_redraw();
            return;
        }
        let Some(s) = self.edit.session() else {
            self.edit_unavailable();
            return;
        };
        let p = s.permissions();
        if !(p.modify || p.owner) {
            self.forms_message(text::T::CannotEdit.get(), T::DNoPermission.get().into());
            return;
        }
        self.edit_finish_typing();
        self.edit.field = None;
        self.edit.strip = false;
        self.edit.tool = crate::edit::Tool::None;
        self.edit.gesture = None;
        self.edit.deselect();
        self.edit.forms.design = Some(Designer::default());
        self.edit.forms.boxes = None;
        self.forms_boxes();
        self.request_redraw();
    }

    /// A press on a page while the designer is on.
    pub(super) fn forms_design_press(&mut self, page: usize, p: Point) -> bool {
        let tool = match &self.edit.forms.design {
            Some(d) => d.tool,
            None => return false,
        };
        let boxes = self.forms_boxes();
        let tol = self.forms_tol(HANDLE_PX);
        let hit = boxes.iter().rev().find(|b| b.page == page && b.rect.inflate(tol * 0.5, tol * 0.5).contains(p)).cloned();
        let selected = self.edit.forms.design.as_ref().and_then(|d| d.selected);
        let sel_box = selected.and_then(|s| boxes.iter().find(|b| (b.field, b.widget) == s && b.page == page)).cloned();
        let shift = self.modifiers.shift_key();
        let Some(d) = self.edit.forms.design.as_mut() else { return false };
        match tool {
            DesignTool::Select => {
                if let (Some(b), false, false) = (&sel_box, shift, d.several()) {
                    if let Some(h) = forms::handle_at(b.rect, p, tol) {
                        d.drag = Some(DesignDrag::Resize { page, field: b.field, widget: b.widget, start: b.rect, handle: h, to: p });
                        return true;
                    }
                }
                match hit {
                    // Shift+click: in or out of the selection.
                    Some(b) if shift => {
                        d.toggle((b.field, b.widget));
                        self.forms_design_props();
                    }
                    // A press on one of several selected: they move together.
                    Some(b) if d.several() && d.is_selected((b.field, b.widget)) => {
                        let start: Vec<((usize, usize), Rect)> = d
                            .selection()
                            .into_iter()
                            .filter_map(|w| boxes.iter().find(|x| (x.field, x.widget) == w && x.page == page).map(|x| (w, x.rect)))
                            .collect();
                        d.drag = Some(DesignDrag::Group { page, start, from: p, to: p });
                    }
                    Some(b) => {
                        d.also.clear();
                        d.selected = Some((b.field, b.widget));
                        d.drag = Some(DesignDrag::Move { page, field: b.field, widget: b.widget, start: b.rect, from: p, to: p });
                        let f = self.edit.session().and_then(|s| s.forms().fields.get(b.field).cloned());
                        if let (Some(f), Some(d)) = (f, self.edit.forms.design.as_mut()) {
                            d.props = Some(PropsEdit::of(b.field, b.widget, &f));
                        }
                    }
                    // On no widget: a rubber band (Shift adds to the selection).
                    None => {
                        if !shift {
                            d.selected = None;
                            d.also.clear();
                            d.props = None;
                        }
                        d.drag = Some(DesignDrag::Marquee { page, from: p, to: p, add: shift });
                    }
                }
            }
            DesignTool::TabOrder => {
                if let Some(b) = hit {
                    if d.tab_page.is_some_and(|pg| pg != page) {
                        d.tab.clear();
                    }
                    d.tab_page = Some(page);
                    if !d.tab.contains(&(b.field, b.widget)) {
                        d.tab.push((b.field, b.widget));
                    }
                }
            }
            _ => d.drag = Some(DesignDrag::Create { page, from: p, to: p }),
        }
        self.edit.forms.touch();
        self.ui_changed();
        true
    }

    /// The pointer moved with the button down while the designer is on.
    pub(super) fn forms_design_drag(&mut self, c: Point) -> bool {
        let Some(page) = self.edit.forms.design.as_ref().and_then(|d| d.drag.as_ref()).map(DesignDrag::page) else { return false };
        let Some(p) = self.forms_point_on(c, page) else { return true };
        if let Some(drag) = self.edit.forms.design.as_mut().and_then(|d| d.drag.as_mut()) {
            drag.set_to(p);
        }
        self.request_redraw();
        true
    }

    /// The properties popover follows the selection: one widget's, none
    /// for several.
    fn forms_design_props(&mut self) {
        let one = self.edit.forms.design.as_ref().filter(|d| !d.several()).and_then(|d| d.selected);
        let f = one.and_then(|(fi, _)| self.edit.session().and_then(|s| s.forms().fields.get(fi).cloned()));
        if let Some(d) = self.edit.forms.design.as_mut() {
            d.props = match (one, f) {
                (Some((fi, w)), Some(f)) => Some(PropsEdit::of(fi, w, &f)),
                _ => None,
            };
        }
    }

    /// Run `ops` as one undo step (each a widget's new place), then show it.
    fn forms_design_rects(&mut self, rects: Vec<((usize, usize), usize, Rect)>) {
        if rects.is_empty() || !self.edit_may_change() {
            return;
        }
        let mut join = false;
        for ((field, widget), page, r) in rects {
            let Some(geo) = self.edit.session().and_then(|s| s.page(page).copied()) else { continue };
            let u = geo.to_page.inverse().transform_rect_bbox(r);
            if self.forms_run(Op::WidgetRect { field, widget, rect: [u.x0, u.y0, u.x1, u.y1] }, join).is_none() {
                break;
            }
            join = true;
        }
        self.edit_apply();
    }

    /// Line up the selected widgets of the first one's page.
    fn forms_design_align(&mut self, a: forms::Align) {
        let sel = self.edit.forms.design.as_ref().map(|d| d.selection()).unwrap_or_default();
        let boxes = self.forms_boxes();
        let Some(page) = sel.first().and_then(|w| boxes.iter().find(|b| (b.field, b.widget) == *w)).map(|b| b.page) else { return };
        let on: Vec<((usize, usize), Rect)> =
            sel.iter().filter_map(|w| boxes.iter().find(|b| (b.field, b.widget) == *w && b.page == page).map(|b| (*w, b.rect))).collect();
        if on.len() < a.needs() {
            return;
        }
        let rects: Vec<Rect> = on.iter().map(|x| x.1).collect();
        let moved = forms::align(&rects, a);
        let changes = on.iter().zip(moved).filter(|((_, r), n)| (r.x0 - n.x0).abs() + (r.y0 - n.y0).abs() > 1e-6).map(|((w, _), n)| (*w, page, n)).collect();
        self.forms_design_rects(changes);
    }

    /// The button went up while the designer is on.
    pub(super) fn forms_design_release(&mut self) -> bool {
        let Some(d) = self.edit.forms.design.as_mut() else { return false };
        let Some(drag) = d.drag.take() else { return false };
        let tool = d.tool;
        let click = self.forms_tol(CLICK_PX);
        let snap = self.forms_tol(SNAP_PX);
        let (page, rect, target) = match drag {
            DesignDrag::Create { page, from, to } => (page, forms::created_rect(tool, from, to, click), None),
            DesignDrag::Move { page, field, widget, start, from, to } => {
                if (to - from).hypot() < click {
                    self.ui_changed();
                    return true;
                }
                let moved = start + (to - from);
                let boxes = self.forms_boxes();
                (page, moved + design_snap(&boxes, page, moved, &[(field, widget)], snap), Some((field, widget)))
            }
            DesignDrag::Marquee { page, from, to, add } => {
                if (to - from).hypot() >= click {
                    let boxes = self.forms_boxes();
                    let picked = forms::marquee_pick(&boxes, page, Rect::from_points(from, to));
                    if let Some(d) = self.edit.forms.design.as_mut() {
                        d.select_all_of(picked, add);
                    }
                    self.forms_design_props();
                }
                self.edit.forms.touch();
                self.ui_changed();
                return true;
            }
            DesignDrag::Group { page, start, from, to } => {
                if (to - from).hypot() < click {
                    self.ui_changed();
                    return true;
                }
                let boxes = self.forms_boxes();
                let v = group_offset(&boxes, page, &start, to - from, snap);
                self.forms_design_rects(start.into_iter().map(|(w, r)| (w, page, r + v)).collect());
                return true;
            }
            DesignDrag::Resize { page, field, widget, start, handle, to } => (page, forms::resize(start, handle, to, 4.0), Some((field, widget))),
        };
        if !self.edit_may_change() {
            return true;
        }
        let Some(geo) = self.edit.session().and_then(|s| s.page(page).copied()) else { return true };
        let u = geo.to_page.inverse().transform_rect_bbox(rect);
        let user = [u.x0, u.y0, u.x1, u.y1];
        match target {
            Some((field, widget)) => {
                if self.forms_run(Op::WidgetRect { field, widget, rect: user }, false).is_some() {
                    self.edit_apply();
                }
            }
            None => self.forms_design_create(tool, page, user),
        }
        true
    }

    fn forms_design_create(&mut self, tool: DesignTool, page: usize, user: [f64; 4]) {
        let group = self.edit.forms.design.as_ref().and_then(|d| d.radio_group.clone());
        let Some(s) = self.edit.session() else { return };
        let taken: Vec<String> = s.forms().fields.iter().map(|f| f.name.clone()).collect();
        let count = group.as_deref().and_then(|g| s.forms().fields.iter().find(|f| f.name == g)).map_or(0, |f| f.widgets.len());
        let spec = forms::new_field(tool, &taken, group.as_deref(), count, page, user);
        let name = spec.name.clone();
        if let Some(OpReport::Field(fi)) = self.forms_run(Op::AddField(Box::new(spec)), false) {
            self.edit_apply();
            let f = self.edit.session().and_then(|s| s.forms().fields.get(fi).cloned());
            if let Some(d) = self.edit.forms.design.as_mut() {
                let w = f.as_ref().map_or(0, |f| f.widgets.len().saturating_sub(1));
                d.selected = Some((fi, w));
                d.props = f.as_ref().map(|f| PropsEdit::of(fi, w, f));
                if tool == DesignTool::Radio {
                    // More buttons of the same group with the next drags.
                    d.radio_group = Some(name);
                } else {
                    d.tool = DesignTool::Select;
                }
            }
            self.forms_changed();
        }
    }

    fn forms_design_selected(&self) -> Option<(usize, usize)> {
        self.edit.forms.design.as_ref().and_then(|d| d.selected)
    }

    fn forms_design_delete(&mut self) {
        let sel = self.edit.forms.design.as_ref().map(|d| d.selection()).unwrap_or_default();
        if sel.is_empty() || !self.edit_may_change() {
            return;
        }
        // Every selected field, one undo step; the last first (the indices
        // of the others stay).
        let mut fields: Vec<usize> = sel.iter().map(|w| w.0).collect();
        fields.sort_unstable_by(|a, b| b.cmp(a));
        fields.dedup();
        let mut join = false;
        for field in fields {
            if self.forms_run(Op::DeleteField { field }, join).is_none() {
                break;
            }
            join = true;
        }
        if join {
            if let Some(d) = self.edit.forms.design.as_mut() {
                d.selected = None;
                d.also.clear();
                d.props = None;
            }
            self.edit_apply();
        }
    }

    /// The selected field's spec at its place (page space `offset` added).
    fn forms_spec_of(&mut self, field: usize, widget: usize, offset: f64) -> Option<pdfrust_annot::designer::NewField> {
        let s = self.edit.session()?;
        let f = s.forms().fields.get(field)?.clone();
        let (page, r) = s.widget_rect(field, widget)?;
        let geo = *s.page(page)?;
        let u = geo.to_page.inverse().transform_rect_bbox(r + pdfrust_core::kurbo::Vec2::new(0.0, offset));
        Some(forms::spec_of(&f, widget, page, [u.x0, u.y0, u.x1, u.y1]))
    }

    fn forms_design_duplicate(&mut self) {
        let Some((field, widget)) = self.forms_design_selected() else { return };
        if !self.edit_may_change() {
            return;
        }
        let Some(mut spec) = self.forms_spec_of(field, widget, 0.0) else { return };
        // Below the original (or above it at the bottom of the page).
        let h = (spec.rect[3] - spec.rect[1]) + 6.0;
        let room = spec.rect[1] - h;
        let dy = if room > 0.0 { -h } else { h };
        spec.rect = [spec.rect[0], spec.rect[1] + dy, spec.rect[2], spec.rect[3] + dy];
        let taken: Vec<String> = self.edit.session().map(|s| s.forms().fields.iter().map(|f| f.name.clone()).collect()).unwrap_or_default();
        let base = spec.name.trim_end_matches(|c: char| c.is_ascii_digit()).to_owned();
        spec.name = forms::new_name(&taken, if base.is_empty() { "Field" } else { &base });
        if matches!(spec.kind, pdfrust_annot::designer::NewFieldKind::Radio { .. }) {
            // A radio button: another button of the same group.
            spec.name = self.edit.session().and_then(|s| s.forms().fields.get(field).map(|f| f.name.clone())).unwrap_or(spec.name);
            spec.kind = pdfrust_annot::designer::NewFieldKind::Radio { export: format!("Choice{}", taken.len() + 1) };
        }
        if let Some(OpReport::Field(fi)) = self.forms_run(Op::AddField(Box::new(spec)), false) {
            self.edit_apply();
            let w = self.edit.session().and_then(|s| s.forms().fields.get(fi).map(|f| f.widgets.len().saturating_sub(1))).unwrap_or(0);
            if let Some(d) = self.edit.forms.design.as_mut() {
                d.selected = Some((fi, w));
                d.props = None;
            }
            self.forms_changed();
        }
    }

    fn forms_design_copy(&mut self) {
        let Some((field, widget)) = self.forms_design_selected() else { return };
        let text = self.edit.forms.design.as_ref().and_then(|d| d.props.as_ref()).map(|p| p.pages.clone()).unwrap_or_default();
        let pages = match pdfrust_edit::parse_pages(&crate::pagetools::text::pages_input(&text), self.vp.page_count()) {
            Ok(p) => p,
            Err(e) => {
                if let Some(p) = self.edit.forms.design.as_mut().and_then(|d| d.props.as_mut()) {
                    p.error = Some(crate::pagetools::text::range_error(&e));
                }
                return;
            }
        };
        if !self.edit_may_change() {
            return;
        }
        if self.forms_run(Op::DuplicateWidget { field, widget, pages }, false).is_some() {
            if let Some(p) = self.edit.forms.design.as_mut().and_then(|d| d.props.as_mut()) {
                p.pages.clear();
                p.error = None;
            }
            self.edit_apply();
        }
    }

    fn forms_design_apply(&mut self) {
        let Some(p) = self.edit.forms.design.as_ref().and_then(|d| d.props.clone()) else { return };
        if !self.edit_may_change() {
            return;
        }
        let new_name = match p.original_name.rsplit_once('.') {
            Some((parent, _)) => format!("{parent}.{}", p.name.trim()),
            None => p.name.trim().to_owned(),
        };
        let taken = self.edit.session().is_some_and(|s| new_name != p.original_name && s.forms().index_of(&new_name).is_some());
        if taken || p.name.trim().is_empty() || p.name.contains('.') {
            let why = format!("\"{new_name}\"");
            if let Some(pp) = self.edit.forms.design.as_mut().and_then(|d| d.props.as_mut()) {
                pp.error = Some(why);
            }
            return;
        }
        // The field is changed in place (`EditSession::edit_field`): its
        // scripts, actions, widgets and tab order stay. One undo step with
        // the renaming.
        let Some(was) = self.edit.session().and_then(|s| s.forms().fields.get(p.field).map(|f| PropsEdit::of(p.field, p.widget, f))) else { return };
        let edit = p.field_edit(&was);
        let mut join = false;
        if new_name != p.original_name {
            if self.forms_run(Op::RenameField { field: p.field, name: p.name.trim().to_owned() }, false).is_none() {
                return;
            }
            join = true;
        }
        if edit != pdfrust_annot::designer::FieldEdit::default() {
            if self.forms_run(Op::EditField { field: p.field, edit: Box::new(edit) }, join).is_none() {
                if join {
                    self.edit_apply();
                }
                return;
            }
            join = true;
        }
        if !join {
            return;
        }
        self.edit_apply();
        let f = self.edit.session().and_then(|s| s.forms().fields.get(p.field).cloned());
        if let Some(d) = self.edit.forms.design.as_mut() {
            d.props = f.as_ref().map(|f| {
                // What the field entries do not say is kept from the popover.
                let mut n = PropsEdit::of(p.field, p.widget, f);
                (n.border, n.border_color, n.background, n.background_color, n.caption) =
                    (p.border, p.border_color, p.background, p.background_color, p.caption.clone());
                n
            });
        }
        self.forms_changed();
    }

    /// Keys while the designer is on (Delete, Escape, arrows nudge).
    pub(super) fn forms_design_key(&mut self, named: Option<winit::keyboard::NamedKey>, egui_consumed: bool) -> bool {
        use winit::keyboard::NamedKey as K;
        if self.edit.forms.design.is_none() || egui_consumed {
            return false;
        }
        match named {
            Some(K::Delete) => {
                self.forms_design_delete();
                true
            }
            Some(K::Escape) => {
                if let Some(d) = self.edit.forms.design.as_mut() {
                    if d.drag.take().is_none() {
                        if d.tool != DesignTool::Select {
                            d.tool = DesignTool::Select;
                        } else if !std::mem::take(&mut d.also).is_empty() {
                            d.props = None;
                        } else if d.selected.take().is_none() {
                            self.forms_toggle_design();
                            self.ui_changed();
                            return true;
                        } else {
                            d.props = None;
                        }
                    }
                }
                self.edit.forms.touch();
                self.ui_changed();
                true
            }
            Some(k @ (K::ArrowLeft | K::ArrowRight | K::ArrowUp | K::ArrowDown)) => {
                let sel = self.edit.forms.design.as_ref().map(|d| d.selection()).unwrap_or_default();
                if sel.is_empty() {
                    return false;
                }
                let step = if self.modifiers.shift_key() { 10.0 } else { 1.0 };
                let v = match k {
                    K::ArrowLeft => pdfrust_core::kurbo::Vec2::new(-step, 0.0),
                    K::ArrowRight => pdfrust_core::kurbo::Vec2::new(step, 0.0),
                    K::ArrowUp => pdfrust_core::kurbo::Vec2::new(0.0, -step),
                    _ => pdfrust_core::kurbo::Vec2::new(0.0, step),
                };
                // Every selected widget, one undo step.
                let moved: Vec<((usize, usize), usize, Rect)> =
                    sel.into_iter().filter_map(|w| self.edit.session().and_then(|s| s.widget_rect(w.0, w.1)).map(|(page, r)| (w, page, r + v))).collect();
                self.forms_design_rects(moved);
                true
            }
            _ => false,
        }
    }

    /// The cursor over a page while the designer is on.
    pub(super) fn forms_design_cursor(&mut self, page: usize, p: Point) -> u8 {
        let Some(tool) = self.edit.forms.design.as_ref().map(|d| d.tool) else { return 0 };
        if tool.creates() {
            return 2;
        }
        let boxes = self.forms_boxes();
        let tol = self.forms_tol(HANDLE_PX);
        let sel = self.forms_design_selected();
        if let Some(b) = sel.and_then(|s| boxes.iter().find(|b| (b.field, b.widget) == s && b.page == page)) {
            if let Some(h) = forms::handle_at(b.rect, p, tol) {
                return match h {
                    0 | 4 => 4,
                    2 | 6 => 5,
                    3 | 7 => 6,
                    _ => 7,
                };
            }
        }
        if boxes.iter().any(|b| b.page == page && b.rect.contains(p)) {
            return if tool == DesignTool::TabOrder { 1 } else { 3 };
        }
        0
    }
}

/// A widget moved in the designer snaps to the other widgets' edges and
/// centres this close (logical pixels).
const SNAP_PX: f64 = 5.0;

/// The snap of `moving` (page space) to the widgets of `page` but
/// `exclude`.
fn design_snap(boxes: &[forms::FieldBox], page: usize, moving: Rect, exclude: &[(usize, usize)], tol: f64) -> pdfrust_core::kurbo::Vec2 {
    let others: Vec<Rect> = boxes.iter().filter(|b| b.page == page && !exclude.contains(&(b.field, b.widget))).map(|b| b.rect).collect();
    forms::snap_offset(moving, &others, tol)
}

/// How far a group drag by `v` moves the widgets of `start`: snapped as
/// their bounding box.
fn group_offset(boxes: &[forms::FieldBox], page: usize, start: &[((usize, usize), Rect)], v: pdfrust_core::kurbo::Vec2, tol: f64) -> pdfrust_core::kurbo::Vec2 {
    let Some(bbox) = start.iter().map(|(_, r)| *r).reduce(|a, b| a.union(b)) else { return v };
    let ids: Vec<(usize, usize)> = start.iter().map(|(w, _)| *w).collect();
    v + design_snap(boxes, page, bbox + v, &ids, tol)
}

fn filter(f: DataFormat) -> (&'static str, &'static [&'static str]) {
    match f {
        DataFormat::Fdf => (T::FdfFiles.get(), &["fdf"]),
        DataFormat::Xfdf => (T::XfdfFiles.get(), &["xfdf", "xml"]),
        DataFormat::Csv => (T::CsvFiles.get(), &["csv"]),
    }
}
