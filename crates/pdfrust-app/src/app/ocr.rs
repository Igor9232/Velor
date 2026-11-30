//! Text recognition (OCR) wired into the application: the shown document
//! for the analysis and the "looks scanned" hint, the view for the order a
//! job reads pages in, recognized pages handed to search and selection,
//! the menu's state, and the commands (`ocr_ui::Action`). The interface
//! and its state are `ocr_ui.rs`; `app.rs` only calls [`App::ocr_frame`],
//! [`App::ocr_action`] and `Ocr::show`.

use std::ops::Range;

use pdfrust_core::PageSource;

use super::{now_secs, visible_pages, App};
use crate::l10n::Text;
use crate::ocr_job::scope_pages;
use crate::ocr_text::overlay;
use crate::ocr_ui::text::T;
use crate::ocr_ui::Action;

impl App {
    /// The current page and the pages in view.
    fn ocr_view(&self) -> (usize, Range<usize>) {
        let cur = self.vp.current_page().unwrap_or(0);
        let vis = match self.vp.layout() {
            Some(l) => visible_pages(l, &self.vp.view_state(self.viewport_origin, now_secs(self.epoch))),
            None => cur..cur + 1,
        };
        (cur, vis)
    }

    /// Each frame: follow the shown document and the view, take what the
    /// recognition threads did.
    pub(super) fn ocr_frame(&mut self) {
        let Some(wake) = self.wake.clone() else { return };
        self.ocr.automated = self.args.screenshot.is_some() || self.args.bench_scroll.is_some() || self.args.quit_after.is_some();
        let has_doc = self.has_doc();
        let doc = if has_doc { self.edit.doc.clone() } else { None };
        let (cur, vis) = self.ocr_view();
        let count = self.vp.page_count();
        // A new document is looked at once its first view is set (the
        // pages in view are the ones analysed for the hint).
        if self.pending_view.is_none() || doc.is_none() {
            self.ocr.set_shown(doc.as_ref(), crate::ocr_job::hint_pages(vis.clone(), count), &wake);
        }
        self.ocr.focus.set(cur, vis);
        let polled = self.ocr.poll();
        let shown = self.ocr.shown_key();
        let pages: Vec<usize> = polled.pages.iter().filter(|(k, _)| Some(*k) == shown).map(|(_, p)| *p).collect();
        if !pages.is_empty() {
            // The recognized text is searched and selected from now on; an
            // open search finds it at once.
            if let Some(s) = &mut self.search {
                s.refresh_pages(&pages);
            }
            if let Some(t) = &mut self.textsel {
                t.invalidate_pages(&pages);
            }
            self.request_redraw();
        }
        let menu = self.ocr.menu_state(has_doc, count);
        let republished = crate::ocr_ui::publish(menu);
        if polled.reload {
            // The open file got the text layer: shown again as saved.
            self.reload();
        }
        if polled.changed || republished {
            self.ui_changed();
        }
    }

    /// A command of text recognition.
    pub(super) fn ocr_action(&mut self, a: Action) {
        let Some(wake) = self.wake.clone() else { return };
        let doc = self.edit.doc.clone().filter(|_| self.has_doc());
        let key = doc.as_ref().map(|d| self.ocr.shown_key().unwrap_or_else(|| overlay().key_of(d)));
        match a {
            Action::Recognize(scope) => {
                let (Some(doc), Some(key)) = (doc, key) else { return };
                let (cur, vis) = self.ocr_view();
                let pages = scope_pages(&scope, cur, vis, doc.page_count());
                if !pages.is_empty() {
                    self.ocr.start(doc, key, pages, &wake);
                }
            }
            Action::AskRange => self.ocr.ask_range(self.vp.page_count()),
            Action::Cancel => self.ocr.cancel(),
            Action::SetLanguage(l) => self.ocr.set_language(l),
            Action::SetForce(on) => self.ocr.set_force(on),
            Action::SetSuggest(on) => self.ocr.set_suggest(on),
            Action::LoadLanguages => self.ocr.load_languages(&wake),
            Action::DismissHint => self.ocr.dismiss_hint(),
            Action::DontSuggest => {
                self.ocr.set_suggest(false);
                self.ocr.dismiss_hint();
            }
            which @ (Action::SaveLayer | Action::RemoveLayer) => {
                let remove = which == Action::RemoveLayer;
                let Some(key) = key else { return };
                let title = if remove { T::RemoveTitle.get() } else { T::SaveTitle.get() };
                let recognized = overlay().count(key);
                self.edit_finish_typing();
                if self.ocr.running() {
                    self.ocr.message(title, T::Busy.get().to_owned());
                } else if !remove && recognized == 0 {
                    self.ocr.message(title, T::NothingRecognized.get().to_owned());
                } else if self.edit.info.security.encrypted {
                    self.ocr.message(title, T::Encrypted.get().to_owned());
                } else if self.edit.dirty() {
                    // (As the page tools: they work on the saved file.)
                    self.ocr.message(title, T::SaveFirst.get().to_owned());
                } else {
                    let here = self.doc.as_ref().is_some_and(|d| d.path.is_file());
                    self.ocr.ask_write(remove, self.signatures.any(), recognized, here);
                }
            }
            Action::Write { remove, here } => {
                let (Some(doc), Some(key), Some(path)) = (doc, key, self.doc.as_ref().map(|d| d.path.clone())) else { return };
                if self.edit.dirty() {
                    self.ocr.message(T::SaveTitle.get(), T::SaveFirst.get().to_owned());
                } else {
                    self.ocr.write(doc, key, path, remove, here, &wake);
                }
            }
            Action::Export(format) => {
                let Some(key) = key else { return };
                let path = self.doc.as_ref().map(|d| d.path.clone());
                self.ocr.export(key, path, format, &wake);
            }
            Action::OpenLanguageSettings => crate::ocr_ui::open_language_settings(),
            Action::CloseDialog => self.ocr.close_dialog(),
        }
        self.ui_changed();
    }
}
