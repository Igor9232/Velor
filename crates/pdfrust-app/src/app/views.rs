//! The application's side of how the shown document is viewed
//! (`docview.rs`): the layers tab (`layers_panel.rs`), the reading mode
//! (`readmode.rs`), the NoZoom reference scale of the display, Fit visible
//! (`fitvisible.rs`) and page by page.
//!
//! A new view of the document replaces the shown one everywhere it is
//! held, the way an edit does (`edit_app.rs`): the engine through
//! `Engine::replace_pages` (its tiles stay until drawn again; pages the new
//! view was handed are not interpreted again), the thumbnails of the pages
//! that may look different, text search and selection (layers hide text),
//! print production and printing (the plain view: never recoloured), the
//! editor (its changes are moved onto the new view).

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use pdfrust_annot::EditSession;
use pdfrust_core::{PageSource, ViewState};
use pdfrust_scene::{Document, EncodeOptions};

use super::{now_secs, visible_pages, App};
use crate::docview::{self, DocView};
use crate::fitvisible::{self, FitVisible};
use crate::layers_panel::{self, Action, Panel};
use crate::overlay::Quad;
use crate::viewport::{Fit, Viewport};

/// Pages measured for Fit visible at most (those in view).
const MAX_FIT_PAGES: usize = 16;

#[derive(Default)]
pub(super) struct Views {
    /// The shown tab's (`app/tabs.rs` parks it with its tab).
    pub(super) doc: DocView,
    fit: FitVisible,
    /// What the layers tab shows, for (document view id, generation).
    panel: Option<(u64, u64, Panel)>,
}

impl Views {
    /// The layers tab's content (`None`: the document has no layers).
    pub(super) fn panel(&self) -> Option<&Panel> {
        self.panel.as_ref().map(|p| &p.2)
    }
}

/// Paper colour as RGBA8 for `Engine::set_paper`.
fn paper_rgba(o: &EncodeOptions) -> [u8; 4] {
    o.paper().components.map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
}

/// Page by page: the parts of the page area outside the shown row are
/// covered with the canvas colour (the neighbours the engine draws there
/// are not shown).
pub(super) fn paged_masks(out: &mut Vec<Quad>, vp: &Viewport, view: &ViewState) {
    let Some(r) = vp.paged_rect() else { return };
    let (w, h) = (view.viewport_px.0 as f64, view.viewport_px.1 as f64);
    let (ox, oy) = (view.viewport_origin_px.0 as f32, view.viewport_origin_px.1 as f32);
    let top = ((r.y0 - view.scroll.y) * view.zoom).clamp(0.0, h);
    let bottom = ((r.y1 - view.scroll.y) * view.zoom).clamp(0.0, h);
    let color = crate::overlay::color(crate::theme::CANVAS_BG);
    if top > 0.5 {
        out.push(Quad { rect: [ox, oy, ox + w as f32, oy + top.round() as f32], color, radius: 0.0 });
    }
    if bottom < h - 0.5 {
        out.push(Quad { rect: [ox, oy + bottom.round() as f32, ox + w as f32, oy + h as f32], color, radius: 0.0 });
    }
}

impl App {
    fn display_scale(&self) -> f64 {
        self.gfx.as_ref().map_or(1.0, |g| g.window.scale_factor())
    }

    /// How the shown view of `base` is encoded now.
    fn view_options(&self, base: EncodeOptions) -> EncodeOptions {
        let s = crate::settings::get();
        docview::view_options(base, self.display_scale(), s.reading.recolor(), s.enhance_thin_lines)
    }

    // ------------------------------------------------------------ documents

    /// A document finished opening (`on_loaded`, before it is handed out):
    /// it becomes the view the tab shows (the layer changes of the same
    /// file kept through F5, the reading mode, the display's NoZoom
    /// scale). A view unlike the file keeps no previews on disk.
    pub(super) fn views_prepare(&mut self, loaded: &mut crate::loader::Loaded, path: &Path) {
        let base = loaded.document.clone();
        let same = self.views.doc.path.as_deref().is_some_and(|p| super::tabs::same_path(p, path));
        self.views.doc.opened(path, &base.layers(), same);
        self.views.fit.cancel();
        self.views.panel = None;
        let options = self.view_options(base.encode_options());
        let t0 = Instant::now();
        let (plain, shown) = docview::compose(&base, &self.views.doc.layers, options);
        if docview::differs_from_file(&self.views.doc.layers, &options) {
            loaded.key = None;
        }
        self.views.doc.plain = Some(plain);
        if !Arc::ptr_eq(&shown, &base) {
            log::info!(
                "view: {} layer change(s) kept, reading mode {:?}, NoZoom scale {:?} ({:.1} ms)",
                self.views.doc.layers.len(),
                options.recolor.map(|r| r.mode),
                options.nozoom_scale,
                t0.elapsed().as_secs_f64() * 1e3
            );
            loaded.source = shown.clone();
            loaded.document = shown;
        }
    }

    /// After `on_loaded` handed the document out: print production and
    /// printing get the plain view, the thumbnails and the engine's paper
    /// follow the shown one.
    pub(super) fn views_shown(&mut self) {
        let (Some(shown), Some(plain)) = (self.edit.doc.clone(), self.views.doc.plain.clone()) else { return };
        if self.edit.edited.is_none() && !Arc::ptr_eq(&shown, &plain) {
            self.prepress.set_document(Some(plain.clone()));
            self.printing.set_document(Some(plain), self.doc.as_ref().map(|d| d.path.as_path()));
        }
        self.views_follow(&shown);
    }

    /// What print production and printing get: the document as shown
    /// (with unsaved changes), in its own colours.
    pub(super) fn views_print_doc(&self) -> Option<Arc<Document>> {
        match &self.edit.edited {
            Some(e) => Some(docview::without_recolor(e)),
            None => self.views.doc.plain.clone().or_else(|| self.edit.doc.clone()),
        }
    }

    /// Thumbnails and the engine's paper as the shown view is.
    fn views_follow(&mut self, shown: &Arc<Document>) {
        let o = shown.encode_options();
        self.thumbs.set_view(o.recolor, !self.views.doc.layers.is_empty());
        let paper = paper_rgba(&o);
        if let Some(g) = &mut self.gfx {
            g.engine.set_paper(paper);
        }
    }

    /// The reading mode or the display changed, or another tab is shown:
    /// the shown view is encoded as they say.
    pub(super) fn views_sync(&mut self) {
        // A Fit visible still measuring belongs to the view as it was.
        self.views.fit.cancel();
        let Some(shown) = self.edit.doc.clone() else { return };
        let plain = self.views.doc.plain.clone().unwrap_or_else(|| shown.clone());
        let options = self.view_options(plain.encode_options());
        let (new_plain, new_shown) = docview::restyle(&plain, &shown, options);
        if Arc::ptr_eq(&new_shown, &shown) && Arc::ptr_eq(&new_plain, &plain) {
            self.views_follow(&shown);
            return;
        }
        self.views_swap(new_shown, new_plain, false);
    }

    /// Show `shown` (and give `plain` to print production and printing)
    /// instead of the current view; `layers_changed`: what is visible
    /// changed (else only how pages are encoded). Returns whether it did.
    fn views_swap(&mut self, shown: Arc<Document>, plain: Arc<Document>, layers_changed: bool) -> bool {
        let Some(old) = self.edit.doc.clone() else { return false };
        if self.edit.session.is_some() && !self.views_rebase(&shown) {
            return false;
        }
        let t0 = Instant::now();
        let n = shown.page_count();
        let all: Vec<usize> = (0..n).collect();
        if layers_changed {
            let changed = docview::changed_layers(&old, &shown);
            for p in docview::affected_pages(&old, &changed, n) {
                self.thumbs.forget(p as u32);
            }
        }
        self.views.doc.plain = Some(plain.clone());
        self.edit.doc = Some(shown.clone());
        if self.edit.session.is_some() {
            // The engine, printing and print production get the edited
            // pages of the new view.
            self.edit_apply_pages(&all);
        } else {
            if let Some(src) = self.source.clone() {
                // Every page: those the new view was handed are encoded
                // again (no interpretation), the others recorded again;
                // tiles stay on screen until drawn anew.
                let turned = src.replaced(shown.clone() as Arc<dyn PageSource>, &all);
                self.source = Some(turned.clone());
                let pages: Vec<u32> = (0..n as u32).collect();
                if let Some(g) = &mut self.gfx {
                    drop(g.engine.replace_pages(turned, &pages));
                }
            }
            self.prepress.set_edited_document(plain.clone());
            self.printing.set_document(Some(plain), self.doc.as_ref().map(|d| d.path.as_path()));
        }
        if layers_changed {
            if let Some(s) = &mut self.search {
                s.set_document(Some(shown.clone()));
            }
            if let Some(t) = &mut self.textsel {
                t.set_document(Some(shown.clone()));
            }
            let text = self.ui.search_text().to_owned();
            if self.ui.search_open() && !text.is_empty() {
                self.start_search(&text);
            }
            self.search_marks.0 = u64::MAX;
        }
        if self.preview_key.is_some() && docview::differs_from_file(&self.views.doc.layers, &shown.encode_options()) {
            // Previews of this view are not the file's.
            self.preview_key = None;
            self.install_capture();
        }
        self.views_follow(&shown);
        self.views.doc.generation += 1;
        log::info!(
            "view: swapped ({}; {} page(s)) in {:.1} ms",
            if layers_changed { "layers" } else { "encoding" },
            n,
            t0.elapsed().as_secs_f64() * 1e3
        );
        self.ui_changed();
        true
    }

    /// Move the editor's changes onto the view `doc` (the same file).
    fn views_rebase(&mut self, doc: &Arc<Document>) -> bool {
        // Tried first, so that a refusal loses nothing.
        if let Err(e) = EditSession::new_with_password(doc.clone(), self.edit.password_bytes()) {
            log::warn!("view: the changes cannot follow a new view ({e}); the view stays");
            return false;
        }
        let Some(s) = self.edit.session.take() else { return true };
        match EditSession::rebase_with_password(doc.clone(), s.into_changes(), self.edit.password_bytes()) {
            Ok(s) => {
                self.edit.session = Some(s);
                true
            }
            Err(e) => {
                log::warn!("view: the changes could not be moved to the new view: {e}");
                self.edit.message = Some((crate::l10n::t(crate::edit::text::T::CannotEdit).into(), e));
                false
            }
        }
    }

    // -------------------------------------------------------------- layers

    /// A change asked for in the layers tab.
    pub(super) fn views_layers(&mut self, a: Action) {
        let Some(shown) = self.edit.doc.clone() else { return };
        let changes = match &a {
            Action::Collapse(key, collapse) => {
                if *collapse {
                    self.views.doc.collapsed.insert(*key);
                } else {
                    self.views.doc.collapsed.remove(key);
                }
                self.views.doc.generation += 1;
                self.ui_changed();
                return;
            }
            Action::Set(id, on) => vec![(*id, *on)],
            Action::ShowAll => layers_panel::all_changes(&shown.layers(), true),
            Action::HideAll => layers_panel::all_changes(&shown.layers(), false),
            Action::Reset => layers_panel::reset_changes(&shown),
        };
        if changes.is_empty() {
            return;
        }
        let plain = self.views.doc.plain.clone().unwrap_or_else(|| shown.clone());
        let made = shown.with_layers(&changes).and_then(|s| {
            let p = if Arc::ptr_eq(&plain, &shown) { s.clone() } else { plain.with_layers(&changes)? };
            Ok((s, p))
        });
        let (new_shown, new_plain) = match made {
            Ok(v) => v,
            Err(e) => {
                log::warn!("layers: the change cannot be made ({e})");
                return;
            }
        };
        let before = self.views.doc.layers.clone();
        match &a {
            Action::Set(id, on) => self.views.doc.push(*id, *on),
            Action::Reset => self.views.doc.layers.clear(),
            _ => self.views.doc.layers = changes.clone(),
        }
        log::info!("layers: {a:?}");
        if !self.views_swap(new_shown, new_plain, true) {
            self.views.doc.layers = before;
        }
        self.views.doc.generation += 1;
    }

    /// Keep the layers tab's content up to date (cheap when nothing changed).
    pub(super) fn views_refresh_panel(&mut self) {
        let Some(doc) = self.edit.doc.clone().filter(|_| self.has_doc()) else {
            self.views.panel = None;
            return;
        };
        let layers = doc.layers();
        if layers.is_empty() {
            self.views.panel = None;
            return;
        }
        let key = (doc.id(), self.views.doc.generation);
        if matches!(&self.views.panel, Some((i, g, _)) if (*i, *g) == key) {
            return;
        }
        let changed = !layers_panel::reset_changes(&doc).is_empty();
        let panel = Panel::build(&layers, |id| doc.layer_visible(id), &self.views.doc.collapsed, changed);
        self.views.panel = Some((key.0, key.1, panel));
    }

    /// For the interface cache key: what the layers tab, the reading mode
    /// menu, the zoom menu's Fit visible and the layout menu's page by page
    /// show.
    pub(super) fn views_ui_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.views.panel.as_ref().map(|p| (p.0, p.1)).hash(&mut h);
        crate::settings::get().reading.hash(&mut h);
        (self.vp.fits_visible(), self.vp.paged()).hash(&mut h);
        h.finish()
    }

    // --------------------------------------------------------- fit visible

    /// Ctrl+3: fit the content of the pages in view to the width (fit
    /// width until their bounds are known).
    pub(super) fn views_fit_visible(&mut self) {
        if !self.has_doc() {
            return;
        }
        let now = now_secs(self.epoch);
        let (Some(layout), Some(doc)) = (self.vp.layout().cloned(), self.edit.doc.clone()) else { return };
        let view = self.vp.view_state(self.viewport_origin, now);
        let mut pages: Vec<usize> = visible_pages(&layout, &view).take(MAX_FIT_PAGES).collect();
        if let Some(c) = self.vp.current_page() {
            for p in layout.row_pages(c) {
                if !pages.contains(&p) {
                    pages.push(p);
                }
            }
        }
        self.vp.fit_width(now);
        if let Some(b) = self.views.fit.request(&doc, pages, self.wake.clone()) {
            self.views_fit_apply(&b, now);
        }
        self.ui_changed();
    }

    fn views_fit_apply(&mut self, bounds: &[(usize, Option<pdfrust_core::kurbo::Rect>)], now: f64) {
        // Only while the view is still as Ctrl+3 left it (no zoom since).
        if self.vp.fit() != Some(Fit::Width) {
            return;
        }
        let Some(layout) = self.vp.layout().cloned() else { return };
        match fitvisible::content_span(&layout, self.rotation, bounds) {
            Some(span) => {
                self.vp.fit_visible(span, now);
                self.ui_changed();
            }
            None => log::info!("fit visible: the pages in view are blank; fitting the width"),
        }
    }

    /// Once per frame: content bounds that arrived.
    pub(super) fn views_frame(&mut self, now: f64) {
        if !self.views.fit.waiting() {
            return;
        }
        if let Some(b) = self.views.fit.poll() {
            self.views_fit_apply(&b, now);
        }
    }

    // --------------------------------------------------------- page by page

    pub(super) fn views_set_paged(&mut self, on: bool) {
        if self.has_doc() {
            self.vp.set_paged(on);
            log::info!("view: {}", if on { "page by page" } else { "continuous" });
            self.ui_changed();
        }
    }
}
