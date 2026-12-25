//! The application's side of the settings: applying a change from the
//! settings dialog (theme, recent list, preview cache), following the
//! Windows theme, and the default view of a new document.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use pdfrust_core::EngineConfig;

use super::{App, AppEvent};
use crate::args::InitialZoom;
use crate::previews::{self, PreviewCache};
use crate::recent::{self, Recent};
use crate::settings::{self, Change};
use crate::theme::{self, ThemeMode};

impl App {
    /// A change made in the settings dialog: store it and make it so.
    pub(super) fn settings_change(&mut self, c: Change) {
        log::info!("settings: {c:?}");
        let before = settings::get();
        c.store();
        let now = settings::get();
        if c == Change::Reset || now.theme != before.theme {
            self.apply_theme();
        }
        if now.remember_recent != before.remember_recent {
            crate::startup::set_history_off(self.args.no_history || !now.remember_recent);
            if now.remember_recent {
                self.recent = Recent::load(recent::history_file(self.args.no_history));
            } else {
                self.recent.clear();
                self.recent = Recent::load(None);
                // The stored recognized text goes with the history (`ocr_store.rs`).
                crate::ocr_store::clear();
                // So do the copies kept to undo tool writes (`file_undo.rs`).
                crate::file_undo::forget_all();
            }
        }
        if now.keep_previews != before.keep_previews {
            self.set_preview_cache(now.keep_previews);
        }
        if now.overprint != before.overprint && self.has_doc() && !self.edit.dirty() {
            // Overprint is simulated in the pages as they are interpreted:
            // open the shown document again (same place and zoom). One with
            // unsaved changes keeps its pages until it is next opened.
            self.reload();
        }
        if now.reading != before.reading || now.enhance_thin_lines != before.enhance_thin_lines {
            // The shown document in the new colours or line widths
            // (`app/views.rs`).
            self.views_sync();
        }
        self.ui_changed();
    }

    /// Style the interface for the theme setting (and the Windows theme).
    pub(super) fn apply_theme(&mut self) {
        let mode = settings::theme_mode();
        let system = self.egui_ctx.system_theme().map(|t| t == egui::Theme::Light).or_else(theme::system_prefers_light);
        theme::apply(&self.egui_ctx, theme::resolve(mode, system), mode == ThemeMode::System);
        self.tint_caption();
        self.ui_changed();
    }

    /// The title bar in the colour of the header.
    pub(super) fn tint_caption(&self) {
        if let Some(g) = &self.gfx {
            theme::tint_caption(crate::sign_dialog::window_handle(&g.window));
        }
    }

    /// Windows switched between light and dark apps.
    pub(super) fn system_theme_changed(&mut self, t: winit::window::Theme) {
        if settings::theme_mode() == ThemeMode::System {
            theme::apply(&self.egui_ctx, t == winit::window::Theme::Light, true);
            self.tint_caption();
            self.ui_changed();
        }
    }

    /// Start or stop the on-disk preview cache; stopping deletes what it
    /// stored (the dialog asked).
    fn set_preview_cache(&mut self, on: bool) {
        if !on {
            // Dropping the cache waits for its thread, so nothing is
            // written while the folder is deleted.
            self.previews = None;
            self.cache_wants = None;
            settings::delete_previews();
        } else if self.previews.is_none() {
            let wake = {
                let flag = self.wake_pending.clone();
                let proxy = self.proxy.clone();
                let f: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                    if !flag.swap(true, Ordering::AcqRel) {
                        let _ = proxy.send_event(AppEvent::Wake);
                    }
                });
                f
            };
            self.previews = previews::cache_dir(self.args.no_preview_cache)
                .and_then(|dir| PreviewCache::start(dir, previews::DEFAULT_CAP_BYTES, EngineConfig::default().preview_size, wake));
        }
        self.install_capture();
    }

    /// The view of a document opened after the first one: the default zoom
    /// of the settings, on `page` (the one it was left on).
    pub(super) fn apply_default_view(&mut self, page: Option<usize>, now: f64) {
        match settings::default_zoom() {
            InitialZoom::Percent(p) => {
                self.vp.set_zoom_relative(p / 100.0, false, now);
                if let Some(p) = page {
                    self.vp.go_to_page(p);
                }
            }
            InitialZoom::FitPage => {
                self.vp.go_to_page(page.unwrap_or(0));
                self.vp.fit_page(now);
            }
            InitialZoom::FitWidth => {
                if let Some(p) = page {
                    self.vp.go_to_page(p);
                }
            }
        }
    }

    /// Whether a document opens on the page it was left on.
    pub(super) fn restores_position() -> bool {
        let s = settings::get();
        s.restore_position && s.remember_recent
    }
}
