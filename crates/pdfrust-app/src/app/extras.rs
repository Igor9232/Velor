//! The application side of `docextras.rs`: the document's open behaviour,
//! typed link and outline actions, attachments opened as tabs, and what
//! the attachment, properties, destinations and tags interface asks for.

use std::path::Path;
use std::sync::Arc;

use pdfrust_scene::{Action, Dest, DestView, Document, RemoteDest, Target, ViewFit};

use super::{now_secs, App};
use crate::docextras::{self, Dialog, Effect, Prompt, T};
use crate::l10n::Text;
use crate::link_actions::{self, Command, Step};
use crate::nav::{self, Go, SideTab};
use crate::ui::PageMode;

impl App {
    /// The shown document changed (`None`: it is being replaced).
    pub(super) fn extras_document(&mut self, doc: Option<(&Arc<Document>, &Path)>) {
        if doc.is_none() {
            // The document's own layout does not carry over to the next one.
            if let Some(m) = self.extras.layout_before.take() {
                self.page_mode = m;
            }
        }
        self.extras.set_document(doc.map(|d| d.0), doc.map(|d| d.1));
        self.ui_changed();
    }

    /// Whether the view of the document being shown comes from somewhere
    /// else than the document: the page it was left on, the command line,
    /// a reopen after saving.
    pub(super) fn extras_remembered(&self) -> bool {
        self.restore_page.is_some()
            || self.edit.reopen_view.is_some()
            || (!self.cli_view_applied && (self.args.page.is_some() || self.args.zoom.is_some()))
    }

    /// The first view of a document was just set: apply what the document
    /// asks for (once per file in a tab), or the place a link of another
    /// document led here.
    pub(super) fn extras_open_view(&mut self, remembered: bool, now: f64) {
        let path = self.doc.as_ref().map(|d| d.path.clone());
        if let Some(p) = path.as_deref().filter(|p| crate::attachments_panel::is_temp(p)) {
            // A temporary copy of an attachment is not a recent document.
            self.recent.forget(p);
        }
        let pending = path.as_deref().and_then(docextras::take_pending_dest);
        let Some(settings) = self.extras.open_settings().cloned() else { return };
        let same_file = path.is_some() && self.extras.last_opened == path;
        self.extras.last_opened = path;
        if crate::settings::get().honour_open_view {
            let plan = crate::open_behavior::plan(&settings, remembered || pending.is_some());
            if let Some(m) = plan.layout.filter(|_| self.args.page_mode.is_none()) {
                if m != self.page_mode {
                    self.extras.layout_before.get_or_insert(self.page_mode);
                    self.set_page_mode(m);
                }
            }
            if !same_file {
                if let Some(v) = plan.view {
                    self.extras_go_to_view(v, false);
                }
                match plan.panel {
                    Some(crate::open_behavior::Panel::Outline) => self.extras_show_panel(SideTab::Outline),
                    Some(crate::open_behavior::Panel::Thumbnails) => self.extras_show_panel(SideTab::Pages),
                    Some(crate::open_behavior::Panel::Attachments) => {
                        if self.extras.has_attachments() {
                            self.extras_show_panel(SideTab::Attachments);
                        } else {
                            // The list is still being read.
                            self.extras.show_attachments_when_ready = self.extras.summary.is_loading();
                        }
                    }
                    Some(crate::open_behavior::Panel::Layers) => {
                        // (`/UseOC`: the layers tab, when the document has layers.)
                        self.views_refresh_panel();
                        if self.views.panel().is_some() {
                            self.extras_show_panel(SideTab::Layers);
                        }
                    }
                    None => {}
                }
                if plan.right_to_left && !self.views.doc.right_to_left {
                    // Two-page rows read right to left (`/Direction /R2L`).
                    self.views.doc.right_to_left = true;
                    if self.page_mode != PageMode::Single {
                        self.change_view(self.rotation, self.page_mode);
                    }
                }
            }
            if plan.title {
                let title = self.extras.document().and_then(|d| d.document_info().title());
                self.extras.display_title = title;
                self.extras_window_title();
            }
            for a in &settings.open_actions {
                // Never run: a script, a named action, an address ... of
                // `/OpenAction` is only noted.
                log::info!("open action not performed: {a:?}");
            }
        }
        if let Some(d) = pending {
            self.extras_go_remote(d);
        }
        let _ = now;
    }

    fn extras_show_panel(&mut self, tab: SideTab) {
        if !self.ui.sidebar_open() {
            self.ui.toggle_sidebar();
        }
        self.ui.set_side_tab(tab);
        self.ui_changed();
    }

    /// The window title with the document's title (`/DisplayDocTitle`).
    pub(super) fn extras_window_title(&self) {
        let (Some(g), Some(t)) = (&self.gfx, &self.extras.display_title) else { return };
        let dirty = if self.edit.dirty() { "• " } else { "" };
        g.window.set_title(&format!("{dirty}{t} — Velor"));
    }

    /// Per frame: what the background threads produced.
    pub(super) fn poll_extras(&mut self) {
        crate::attachments_panel::retry_cleanup();
        let before = self.extras.change();
        if let Some(h) = &self.nav.hover {
            if !matches!(h.link.target, Target::Uri(_)) {
                let page = h.page as usize;
                self.extras.want_links(page);
            }
        }
        for e in self.extras.poll() {
            match e {
                Effect::OpenPdf(path, dest) => {
                    if let Some(d) = dest {
                        docextras::set_pending_dest(&crate::recent::normalize(&path), d);
                    }
                    self.open_documents(vec![path], None);
                }
                Effect::Copy(text) => self.extras_copy(text),
                Effect::ShowAttachments => self.extras_show_panel(SideTab::Attachments),
            }
        }
        if self.extras.change() != before {
            self.ui_changed();
        }
    }

    fn extras_copy(&mut self, text: String) {
        let text = if cfg!(windows) { text.replace('\n', "\r\n") } else { text };
        // PDFRUST_CLIPBOARD_FILE=path: there instead (automated checks).
        match std::env::var_os("PDFRUST_CLIPBOARD_FILE").filter(|v| !v.is_empty()) {
            Some(path) => {
                if let Err(e) = std::fs::write(&path, text) {
                    log::warn!("could not write {}: {e}", Path::new(&path).display());
                }
            }
            None => {
                if let Some(g) = &mut self.gfx {
                    g.egui_state.set_clipboard_text(text);
                }
            }
        }
    }

    /// What the interface asked for.
    pub(super) fn extras_action(&mut self, a: docextras::Action) {
        use docextras::Action as A;
        match a {
            A::SaveAttachment(i) => self.extras.save_attachment(i),
            A::SaveAll => self.extras.save_all(),
            A::OpenAttachment(i) => self.extras.open_attachment(i),
            A::GoToPage(p) => self.go_to_dest(Dest { page: p, at: None, has_x: false }, true),
            A::SaveInvoiceXml => self.extras.save_invoice_xml(),
            A::ViewInvoiceXml => self.extras.view_invoice_xml(),
            A::OpenDestinations => {
                if self.has_doc() {
                    self.extras.want_dests();
                    self.extras.dialog = Some(Dialog::Destinations);
                }
            }
            A::GoToNamed(name) => {
                let view = self.extras.dests.get().and_then(|l| l.iter().find(|d| d.name == name)).and_then(|d| d.view);
                self.extras.dialog = None;
                match view {
                    Some(v) => self.extras_go_to_view(v, true),
                    None => self.extras.notice(T::LinkNotFollowed.get(), T::RefusedMissing.get()),
                }
            }
            A::CloseDialog => self.extras.dialog = None,
            A::ToggleTag(e) => {
                if !self.extras.tag_open.remove(&e) {
                    self.extras.tag_open.insert(e);
                }
            }
            A::CopyReadingOrder => {
                if let Some(p) = self.vp.current_page() {
                    self.extras.copy_reading_order(p);
                }
            }
            A::ConfirmPrompt => {
                if let Some(Prompt::OpenFile { path, dest }) = self.extras.prompt.take() {
                    if let Some(d) = dest {
                        docextras::set_pending_dest(&crate::recent::normalize(&path), d);
                    }
                    self.open_documents(vec![path], None);
                }
            }
            A::DismissPrompt => self.extras.prompt = None,
        }
        self.extras.touch();
        self.ui_changed();
    }

    /// Show `v`: its page and place, with its zoom or fit.
    pub(super) fn extras_go_to_view(&mut self, v: DestView, remember: bool) {
        let Some(layout) = self.vp.layout().cloned() else { return };
        if v.dest.page >= layout.page_count() {
            return;
        }
        let now = now_secs(self.epoch);
        self.go_to_dest(v.dest, remember);
        let base = self.vp.base_zoom();
        let (w, h) = self.vp.size();
        let zoom = match v.fit {
            ViewFit::Xyz { zoom: Some(z), .. } if z > 0.0 => Some(z),
            ViewFit::Fit | ViewFit::FitB => {
                self.vp.fit_page(now);
                None
            }
            ViewFit::FitV { .. } | ViewFit::FitBV { .. } => {
                self.vp.fit_height(now);
                None
            }
            ViewFit::FitH { .. } | ViewFit::FitBH { .. } => {
                let ext = layout.extent().width;
                (ext > 0.0 && base > 0.0).then(|| w / ext / base)
            }
            ViewFit::FitR { left: Some(l), bottom: Some(b), right: Some(r), top: Some(t) } => {
                let (rw, rh) = ((r - l).abs(), (t - b).abs());
                // A page turned a quarter shows the rectangle turned.
                let (rw, rh) = if layout.page_rect(v.dest.page).width() > layout.page_rect(v.dest.page).height() && rh > rw { (rh, rw) } else { (rw, rh) };
                (rw > 1.0 && rh > 1.0 && base > 0.0).then(|| (w / rw).min(h / rh) / base * 0.95)
            }
            _ => None,
        };
        if let Some(z) = zoom {
            self.vp.set_zoom_relative(z.clamp(0.05, 64.0), false, now);
            // The place again, at the new zoom.
            self.go_to_dest(v.dest, false);
        }
        self.ui_changed();
    }

    /// A place in this document named by a link of another one.
    fn extras_go_remote(&mut self, dest: RemoteDest) {
        let view = match dest {
            RemoteDest::Page { page, fit } => Some(DestView { dest: Dest { page, at: None, has_x: false }, fit }),
            RemoteDest::Named(n) => self.extras.document().and_then(|d| d.named_destination(&n)),
        };
        match view {
            Some(v) => self.extras_go_to_view(v, false),
            None => log::info!("the destination of the link that opened this document was not found"),
        }
    }

    /// A link was clicked: its typed actions, if they are known. Returns
    /// whether it was handled (otherwise `nav.rs` follows its target).
    pub(super) fn extras_follow_link(&mut self, target: &Target) -> bool {
        let Some((page, rect)) = self.extras.pressed_link.take() else { return false };
        let Some(infos) = self.extras.link_infos_now(page as usize) else { return false };
        let Some(info) = link_actions::info_at(&infos, &rect) else { return false };
        if info.actions.is_empty() {
            return false;
        }
        let actions = info.actions.clone();
        let _ = target;
        self.extras_run(&actions)
    }

    /// Outline row `i` was chosen: its typed actions.
    pub(super) fn extras_follow_outline(&mut self, i: usize) -> bool {
        let actions = self.nav.row_actions(i);
        !actions.is_empty() && self.extras_run(&actions)
    }

    /// Carry out a chain of actions (see `link_actions::plan`).
    pub(super) fn extras_run(&mut self, actions: &[Action]) -> bool {
        let dir = self.doc.as_ref().and_then(|d| d.path.parent()).map(Path::to_path_buf);
        match link_actions::plan(actions, dir.as_deref()) {
            // The place, at the reader's zoom (as before typed actions; a
            // named destination or the open view brings its own zoom).
            Step::GoTo(v) => self.go_to_dest(v.dest, true),
            Step::Uri(u) => {
                // The confirmation of `nav.rs`, with the full address.
                if let Go::Prompt(p) = nav::resolve(&Target::Uri(u)) {
                    self.nav.prompt = Some(p);
                    self.nav.hover = None;
                }
            }
            Step::Remote { path, dest } => {
                if path.is_file() {
                    self.extras.prompt = Some(Prompt::OpenFile { path, dest });
                } else {
                    self.extras.notice_with(T::LinkNotFollowed.get(), T::FileMissing.get().to_owned(), Some(path.display().to_string()));
                }
            }
            Step::Embedded { id, name, dest } => self.extras.open_embedded(id, &name, dest),
            Step::Command(c) => self.extras_command(c),
            Step::Refused(r) => {
                let (body, detail) = link_actions::refusal_text(&r);
                self.extras.notice_with(T::LinkNotFollowed.get(), body, detail);
            }
            Step::Nothing => return false,
        }
        self.nav.hover = None;
        self.extras.touch();
        self.ui_changed();
        true
    }

    /// A named action: the reader's own command.
    fn extras_command(&mut self, c: Command) {
        let n = self.vp.page_count();
        match c {
            Command::NextPage => self.vp.next_page(),
            Command::PrevPage => self.vp.prev_page(),
            Command::FirstPage => self.go_to_dest(Dest { page: 0, at: None, has_x: false }, true),
            Command::LastPage if n > 0 => self.go_to_dest(Dest { page: n - 1, at: None, has_x: false }, true),
            Command::LastPage => {}
            Command::Page(p) => self.go_to_dest(Dest { page: p, at: None, has_x: false }, true),
            Command::Back => {
                self.history_step(true);
            }
            Command::Forward => {
                self.history_step(false);
            }
            Command::Print => self.request_print(),
            Command::Find => self.ui.open_search(),
            Command::GoToPage => self.ui.focus_page_field(),
        }
    }
}
