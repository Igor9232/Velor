//! Redaction and sanitizing wired into the application: the commands of
//! their dialogs, the workers (`redact_ui.rs`), letting go of the shown
//! file when the output replaces it, and opening the result. A child of
//! `edit_app` (declared there).
//!
//! (The page tools have a worker of their own in `pagetools.rs`, which is
//! not reachable from here; this is a smaller one of the same pattern.)

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pdfrust_annot::{AnnotOp, Subtype};
use pdfrust_edit::Progress;

use super::super::{App, AppEvent};
use super::EditEvent;
use crate::edit::{Op, Tool};
use crate::l10n::Text;
use crate::redact_ui::{self as ru, RedactCmd, RedactDialog, RewriteEvent, Stage, T as RT};
use crate::sanitize_ui::{self as su, SanitizeCmd, SanitizeDialog, T as ST};

impl App {
    /// How the workers report back.
    fn rewrite_send(&self) -> ru::Send {
        let proxy = Mutex::new(self.proxy.clone());
        Arc::new(move |e| {
            if let Ok(p) = proxy.lock() {
                let _ = p.send_event(AppEvent::Edit(Box::new(EditEvent::Rewrite(e))));
            }
        })
    }

    fn rewrite_password(&self) -> Option<String> {
        self.edit.password.as_ref().map(|p| p.as_str().to_owned()).filter(|p| !p.is_empty())
    }

    /// The file the tools work from, saved: `None` (and a message) when
    /// there are unsaved changes or it is no file.
    fn rewrite_source(&mut self) -> Option<PathBuf> {
        self.edit_finish_typing();
        if self.edit.dirty() {
            self.edit.message = Some((RT::SaveFirstTitle.get().into(), RT::SaveFirstBody.get().into()));
            self.ui_changed();
            return None;
        }
        match self.edit.path.clone().filter(|p| p.is_file()) {
            Some(p) => Some(p),
            None => {
                self.edit.message = Some((RT::SaveFirstTitle.get().into(), RT::NoFile.get().into()));
                self.ui_changed();
                None
            }
        }
    }

    /// The redaction marks of the session, per page.
    fn rewrite_count_marks(&mut self) {
        let mut v = Vec::new();
        if let Some(s) = self.edit.session() {
            for page in 0..s.page_count() {
                let n = s.list_annotations(page).iter().filter(|a| a.subtype == Subtype::Redact).count();
                if n > 0 {
                    v.push((page, n));
                }
            }
        }
        self.edit.redact_marks = Some(v);
        self.ui_changed();
    }

    pub(super) fn redact_action(&mut self, c: RedactCmd) {
        match c {
            RedactCmd::Count => self.rewrite_count_marks(),
            RedactCmd::Open => {
                if self.edit.redact.is_some() || self.edit.sanitize.is_some() {
                    return;
                }
                let Some(path) = self.rewrite_source() else { return };
                let job = now_job();
                let d = RedactDialog::new(path.clone(), job);
                self.edit.redact = Some(d);
                if !ru::spawn_count(self.tabs_shown_id(), job, path, self.rewrite_password(), self.rewrite_send()) {
                    self.edit.redact = None;
                }
            }
            RedactCmd::RemoveMarks => {
                if !self.edit_may_change() || self.edit.annotate_denied().is_some() {
                    return;
                }
                let Some(s) = self.edit.session() else { return };
                let marks: Vec<(usize, pdfrust_annot::Id)> = (0..s.page_count())
                    .flat_map(|p| s.list_annotations(p).into_iter().filter(|a| a.subtype == Subtype::Redact).map(move |a| (p, a.id)))
                    .collect();
                let mut join = false;
                for (page, id) in marks {
                    let op = Op::Annot { op: AnnotOp::Delete { page, id }, author: crate::annot_props::author() };
                    if let Err(e) = self.edit.run(op, join) {
                        log::warn!("redact: {e}");
                        break;
                    }
                    join = true;
                }
                self.edit.deselect();
                self.edit_apply();
            }
            RedactCmd::ChooseOutput => {
                if let Some(d) = &self.edit.redact {
                    let out = d.out.clone();
                    self.rewrite_output_dialog(out, false);
                }
            }
            RedactCmd::Apply => {
                let tab = self.tabs_shown_id();
                let send = self.rewrite_send();
                let password = self.rewrite_password();
                let Some(d) = self.edit.redact.as_mut() else { return };
                if !d.can_apply() {
                    return;
                }
                let wake = send.clone();
                let progress = Arc::new(Progress::with_wake(move || wake(RewriteEvent::Progress)));
                d.progress = Some(progress.clone());
                d.stage = Stage::Running;
                let (source, out, opts, job, in_place, keep) = (d.source.clone(), d.out.clone(), d.options(), d.job, d.in_place(), d.keep_password);
                if in_place {
                    // The shown file is replaced: let go of it first.
                    self.edit_release_document();
                }
                if !ru::spawn_apply(tab, job, source, out, opts, password, keep, progress, send) {
                    if let Some(d) = self.edit.redact.as_mut() {
                        d.stage = Stage::Failed("the worker could not be started".into());
                    }
                }
            }
            RedactCmd::Cancel => {
                if let Some(p) = self.edit.redact.as_ref().and_then(|d| d.progress.clone()) {
                    p.cancel();
                }
            }
            RedactCmd::Close => {
                if !self.edit.redact.as_ref().is_some_and(|d| d.running()) {
                    self.edit.redact = None;
                }
            }
        }
        self.ui_changed();
    }

    pub(super) fn sanitize_action(&mut self, c: SanitizeCmd) {
        match c {
            SanitizeCmd::Open => {
                if self.edit.redact.is_some() || self.edit.sanitize.is_some() {
                    return;
                }
                let Some(path) = self.rewrite_source() else { return };
                let job = now_job();
                self.edit.sanitize = Some(SanitizeDialog::new(path.clone(), job));
                if !ru::spawn_scan(self.tabs_shown_id(), job, path, self.rewrite_password(), self.rewrite_send()) {
                    self.edit.sanitize = None;
                }
            }
            SanitizeCmd::ChooseOutput => {
                if let Some(d) = &self.edit.sanitize {
                    let out = d.out.clone();
                    self.rewrite_output_dialog(out, true);
                }
            }
            SanitizeCmd::MarkCover(i) => {
                let Some(cover) = self.edit.sanitize.as_ref().and_then(|d| d.report.covers.get(i).cloned()) else { return };
                if self.edit.annotate_denied().is_some() || !self.edit_may_change() {
                    return;
                }
                let Some(geo) = self.edit.session().and_then(|s| s.page(cover.page).copied()) else { return };
                let rect = geo.user_rect_to_page(cover.rect);
                let props = self.edit.props_of(Tool::Redact);
                let Some(op) = crate::annot_tools::redact_op(cover.page, &[rect], &props) else { return };
                match self.edit.run(Op::Annot { op, author: crate::annot_props::author() }, false) {
                    Ok(_) => {
                        if let Some(d) = self.edit.sanitize.as_mut() {
                            d.marked.push(i);
                        }
                        self.edit_apply();
                    }
                    Err(e) => self.edit.message = Some((crate::edit::text::T::CannotEdit.get().into(), e)),
                }
            }
            SanitizeCmd::Apply => {
                let tab = self.tabs_shown_id();
                let send = self.rewrite_send();
                let password = self.rewrite_password();
                let dirty = self.edit.dirty();
                let Some(d) = self.edit.sanitize.as_mut() else { return };
                if !d.can_apply(dirty) {
                    return;
                }
                let wake = send.clone();
                let progress = Arc::new(Progress::with_wake(move || wake(RewriteEvent::Progress)));
                d.progress = Some(progress.clone());
                d.stage = su::Stage::Running;
                let (source, out, opts, job, in_place, keep) = (d.source.clone(), d.out.clone(), d.opts.clone(), d.job, d.in_place(), d.keep_password);
                if in_place {
                    self.edit_release_document();
                }
                if !ru::spawn_sanitize(tab, job, source, out, opts, password, keep, progress, send) {
                    if let Some(d) = self.edit.sanitize.as_mut() {
                        d.stage = su::Stage::Failed("the worker could not be started".into());
                    }
                }
            }
            SanitizeCmd::Cancel => {
                if let Some(p) = self.edit.sanitize.as_ref().and_then(|d| d.progress.clone()) {
                    p.cancel();
                }
            }
            SanitizeCmd::Close => {
                if !self.edit.sanitize.as_ref().is_some_and(|d| d.running()) {
                    self.edit.sanitize = None;
                }
            }
        }
        self.ui_changed();
    }

    /// "Save as" for the output of a redaction (or sanitizing).
    fn rewrite_output_dialog(&mut self, current: PathBuf, sanitize: bool) {
        if self.dialog_open {
            return;
        }
        let title = if sanitize { ST::OutputTitle.get() } else { RT::OutputTitle.get() };
        let mut d = rfd::FileDialog::new().set_title(title).add_filter(crate::edit::text::T::PdfDocuments.get(), &["pdf"]);
        if let Some(n) = current.file_name() {
            d = d.set_file_name(n.to_string_lossy());
        }
        if let Some(dir) = current.parent() {
            d = d.set_directory(dir);
        }
        if let Some(g) = &self.gfx {
            d = d.set_parent(&*g.window);
        }
        self.dialog_open = true;
        let tab = self.tabs_shown_id();
        self.tabs_save_dialog(Some(tab));
        let send = self.rewrite_send();
        let spawned = std::thread::Builder::new().name("pdfrust-dialog".into()).spawn(move || {
            let path = d.save_file();
            send(RewriteEvent::Output { tab, sanitize, path });
        });
        if spawned.is_err() {
            self.dialog_open = false;
            self.tabs_save_dialog(None);
        }
    }

    /// Results of the workers and the output dialog.
    pub(super) fn rewrite_event(&mut self, e: RewriteEvent) {
        match e {
            RewriteEvent::Progress => {}
            RewriteEvent::Output { tab, sanitize, path } => {
                self.dialog_open = false;
                self.tabs_save_dialog(None);
                if let (Some(p), true) = (path, self.tabs_show_id(tab)) {
                    let p = if p.extension().is_none() { p.with_extension("pdf") } else { p };
                    if sanitize {
                        if let Some(d) = self.edit.sanitize.as_mut() {
                            d.out = p;
                            d.replace = false;
                        }
                    } else if let Some(d) = self.edit.redact.as_mut() {
                        d.out = p;
                        d.replace = false;
                    }
                }
            }
            RewriteEvent::Counted { tab, job, result } => {
                if !self.tabs_show_id(tab) {
                    return;
                }
                if let Some(d) = self.edit.redact.as_mut().filter(|d| d.job == job) {
                    match result {
                        Ok((pending, notices)) => {
                            d.per_page = ru::per_page(&pending);
                            d.notices = notices;
                            d.stage = Stage::Ready;
                        }
                        Err(m) => d.stage = Stage::Failed(m),
                    }
                }
            }
            RewriteEvent::Scanned { tab, job, result } => {
                if !self.tabs_show_id(tab) {
                    return;
                }
                if let Some(d) = self.edit.sanitize.as_mut().filter(|d| d.job == job) {
                    match result {
                        Ok((report, notices)) => d.scanned(report, notices),
                        Err(m) => d.stage = su::Stage::Failed(m),
                    }
                }
            }
            RewriteEvent::Redacted { tab, job, result } => {
                let shown = self.tabs_show_id(tab);
                let Some(d) = self.edit.redact.as_mut().filter(|d| shown && d.job == job) else {
                    log::warn!("redact: the tab that asked is gone");
                    return;
                };
                let in_place = d.in_place();
                let (source, out) = (d.source.clone(), d.out.clone());
                match result {
                    Ok(o) => {
                        log::info!("redact: {} written; rasterized pages {:?}; {} notices", out.display(), o.report.rasterized, o.report.notices.len());
                        // The report goes with the file: shown once it is
                        // (in a new tab, or this one opened again).
                        ru::stash_report(&out, RT::DoneTitle.get().into(), [vec![RT::DoneBody.fill(&[&ru::file_label(&out)])], ru::report_lines(&o)].concat());
                        self.edit.redact = None;
                        if in_place {
                            self.open_path(out);
                        } else {
                            self.open_documents(vec![out], None);
                        }
                    }
                    Err(m) if in_place => {
                        ru::stash_report(&source, RT::FailedTitle.get().into(), vec![m, RT::OriginalSafe.get().into()]);
                        self.edit.redact = None;
                        self.open_path(source);
                    }
                    Err(m) => d.stage = Stage::Failed(m),
                }
            }
            RewriteEvent::Sanitized { tab, job, result } => {
                let shown = self.tabs_show_id(tab);
                let Some(d) = self.edit.sanitize.as_mut().filter(|d| shown && d.job == job) else {
                    log::warn!("sanitize: the tab that asked is gone");
                    return;
                };
                let in_place = d.in_place();
                let (source, out) = (d.source.clone(), d.out.clone());
                match result {
                    Ok(o) => {
                        log::info!("sanitize: {} written", out.display());
                        ru::stash_report(&out, ST::DoneTitle.get().into(), [vec![RT::DoneBody.fill(&[&ru::file_label(&out)])], su::report_lines(&o)].concat());
                        self.edit.sanitize = None;
                        if in_place {
                            self.open_path(out);
                        } else {
                            self.open_documents(vec![out], None);
                        }
                    }
                    Err(m) if in_place => {
                        ru::stash_report(&source, ST::FailedTitle.get().into(), vec![m, RT::OriginalSafe.get().into()]);
                        self.edit.sanitize = None;
                        self.open_path(source);
                    }
                    Err(m) => d.stage = su::Stage::Failed(m),
                }
            }
        }
        self.ui_changed();
    }
}

/// A number for a job (results of an older one are not taken).
fn now_job() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}
