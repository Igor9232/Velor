//! When egui has to run.
//!
//! egui (`run_ui`, tessellation, `Renderer::update_buffers`, which calls
//! `Queue::write_buffer`) only runs on frames where something it shows or
//! reacts to may have changed. On all other frames the app re-draws the
//! primitives (and the GPU buffers) of the last run unchanged.
//!
//! "Changed" is the union of
//! - events: any window event egui asks a repaint for (pointer, keys, text,
//!   IME, focus, resize, scale factor, occlusion, ...), except pointer moves
//!   and wheel events that start and end inside a document's page area while
//!   egui does not hold the pointer (nothing there reacts to the pointer;
//!   without a document the start screen lives there and gets them all,
//!   see [`pointer_event_needs_egui`]); egui's own
//!   repaint requests (zero delay, or a timer such as a tooltip delay); a new
//!   document status ([`UiCache::invalidate`]);
//! - a change of the derived state egui displays ([`UiKey`]): page number,
//!   page count, zoom, fit mode, document present, drag-and-drop overlay,
//!   panning cursor, HUD on/off, target size, pixels per point, the
//!   scrollbar thumb in whole pixels when egui paints it (fallback without
//!   immediates), the thumbnail panel and its thumbnails, the toolbar being
//!   shown;
//! - the HUD's live numbers: at most every [`HUD_INTERVAL`] s while it is on.

use crate::viewport::Fit;

/// Seconds between HUD refreshes while nothing else makes egui run.
pub const HUD_INTERVAL: f64 = 0.25;

/// The state egui's output depends on, other than events.
#[derive(Debug, Clone, PartialEq)]
pub struct UiKey {
    pub has_doc: bool,
    pub page: Option<usize>,
    pub page_count: usize,
    /// `Viewport::zoom_relative().to_bits()`.
    pub zoom_bits: u64,
    pub fit: Option<Fit>,
    pub hovering_file: bool,
    pub panning: bool,
    pub hud: bool,
    pub target: (u32, u32),
    /// `pixels_per_point.to_bits()`.
    pub ppp_bits: u32,
    /// Scrollbar thumb in whole physical pixels, only while egui paints it.
    pub thumb_px: Option<[i32; 4]>,
    /// Thumbnail panel open, and the thumbnails it shows
    /// (`Thumbs::generation`, 0 while the panel is closed).
    pub sidebar: bool,
    pub thumbs_gen: u64,
    pub toolbar: bool,
    /// What the search bar shows (`Search::change`).
    pub search_gen: u64,
    /// The pointer is over text (I-beam cursor).
    pub text_cursor: bool,
    /// Text is selected (the menu's Copy).
    pub has_selection: bool,
    /// View rotation, degrees (shown in the document properties).
    pub rotation: u32,
    /// Page layout (checked in the menu).
    pub page_mode: crate::ui::PageMode,
    /// What the print production panel and dialog show
    /// (`Prepress::ui_key`, 0 while they are off).
    pub prepress: u64,
    /// What the editing interface shows (`App::edit_ui_key`; 0 without).
    pub edit: u64,
    /// The tab strip (`Tabs::ui_key`: 0 with a single document, else
    /// changes only when the tabs change).
    pub tabs: u64,
    /// Theme and language (`theme::generation`, bumped by every switch).
    pub appearance: u64,
    /// The layers tab, reading mode, Fit visible and page by page
    /// (`App::views_ui_key`).
    pub views: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunReason {
    /// `--egui-every-frame`.
    Forced,
    /// Nothing cached yet.
    First,
    /// An event or egui itself asked for a repaint.
    Invalidated,
    /// Displayed state changed.
    Changed,
    /// HUD refresh.
    Hud,
}

#[derive(Debug, Default)]
pub struct UiCache {
    key: Option<UiKey>,
    dirty: bool,
    last_run: Option<f64>,
}

impl UiCache {
    /// The next frame has to run egui.
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// Whether egui must run this frame (`now` in seconds), and why.
    pub fn decide(&self, key: &UiKey, now: f64, force: bool) -> Option<RunReason> {
        if force {
            return Some(RunReason::Forced);
        }
        let Some(last) = &self.key else { return Some(RunReason::First) };
        if self.dirty {
            return Some(RunReason::Invalidated);
        }
        if last != key {
            return Some(RunReason::Changed);
        }
        if key.hud && self.last_run.is_none_or(|t| now - t >= HUD_INTERVAL) {
            return Some(RunReason::Hud);
        }
        None
    }

    /// egui ran with `key` at `now`.
    pub fn ran(&mut self, key: UiKey, now: f64) {
        self.key = Some(key);
        self.dirty = false;
        self.last_run = Some(now);
    }

    /// Whether the last run showed state other than `key`. The key of a run
    /// is taken before it; what the run's actions and the new page area
    /// change afterwards (a panel toggled, the fit zoom of the new width)
    /// needs one more run, and a frame to make it.
    pub fn is_stale(&self, key: &UiKey) -> bool {
        self.key.as_ref().is_some_and(|k| k != key)
    }

    /// When egui last ran (seconds), for offscreen checks that count runs.
    pub fn last_run(&self) -> Option<f64> {
        self.last_run
    }

    /// After a skipped frame: when the HUD (if on) has to be refreshed so its
    /// numbers do not stay stale once frames stop.
    pub fn hud_refresh_at(&self, key: &UiKey) -> Option<f64> {
        if !key.hud {
            return None;
        }
        Some(self.last_run.map_or(0.0, |t| t + HUD_INTERVAL))
    }
}

/// Whether a pointer move or wheel event has to reach egui on the next
/// frame. While a document fills the page area, events that begin and end
/// inside it cannot change what egui shows (no widget lives there, the HUD
/// is not interactive), unless egui holds the pointer (e.g. dragging the
/// scrollbar or a button press that started on the toolbar). egui still
/// receives the queued events on its next run, so its pointer state never
/// goes wrong, only late.
///
/// Without a document (`page_is_egui`) the page area is egui's own: the
/// start screen's cards, recent files and scrolling, the error card. Every
/// event there has to reach egui at once, or hover highlights stick until
/// the next click.
pub fn pointer_event_needs_egui(page_is_egui: bool, was_in_page: bool, is_in_page: bool, egui_using_pointer: bool) -> bool {
    page_is_egui || egui_using_pointer || !was_in_page || !is_in_page
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> UiKey {
        UiKey {
            has_doc: true,
            page: Some(0),
            page_count: 10,
            zoom_bits: 1.0f64.to_bits(),
            fit: Some(Fit::Width),
            hovering_file: false,
            panning: false,
            hud: false,
            target: (800, 600),
            ppp_bits: 1.0f32.to_bits(),
            thumb_px: None,
            sidebar: false,
            thumbs_gen: 0,
            toolbar: true,
            search_gen: 0,
            text_cursor: false,
            has_selection: false,
            rotation: 0,
            page_mode: crate::ui::PageMode::Single,
            prepress: 0,
            edit: 0,
            tabs: 0,
            appearance: 0,
            views: 0,
        }
    }

    #[test]
    fn first_frame_and_forced_always_run() {
        let c = UiCache::default();
        assert_eq!(c.decide(&key(), 0.0, false), Some(RunReason::First));
        let mut c = UiCache::default();
        c.ran(key(), 0.0);
        assert_eq!(c.decide(&key(), 0.1, true), Some(RunReason::Forced));
    }

    #[test]
    fn unchanged_state_skips_and_events_invalidate() {
        let mut c = UiCache::default();
        c.ran(key(), 0.0);
        assert_eq!(c.decide(&key(), 0.01, false), None);
        assert_eq!(c.decide(&key(), 100.0, false), None, "no timer without the HUD");
        c.invalidate();
        assert_eq!(c.decide(&key(), 0.02, false), Some(RunReason::Invalidated));
        c.ran(key(), 0.02);
        assert_eq!(c.decide(&key(), 0.03, false), None, "a run clears the invalidation");
    }

    #[test]
    fn every_displayed_field_counts() {
        let mut c = UiCache::default();
        c.ran(key(), 0.0);
        let changes: Vec<fn(&mut UiKey)> = vec![
            |k| k.has_doc = false,
            |k| k.page = Some(1),
            |k| k.page = None,
            |k| k.page_count = 11,
            |k| k.zoom_bits = 1.25f64.to_bits(),
            |k| k.fit = None,
            |k| k.fit = Some(Fit::Page),
            |k| k.hovering_file = true,
            |k| k.panning = true,
            |k| k.hud = true,
            |k| k.target = (801, 600),
            |k| k.ppp_bits = 1.5f32.to_bits(),
            |k| k.thumb_px = Some([0, 0, 8, 30]),
            |k| k.sidebar = true,
            |k| k.thumbs_gen = 7,
            |k| k.toolbar = false,
            |k| k.search_gen = 3,
            |k| k.text_cursor = true,
            |k| k.has_selection = true,
            |k| k.rotation = 90,
            |k| k.page_mode = crate::ui::PageMode::Two,
            |k| k.prepress = 5,
            |k| k.tabs = 7,
            |k| k.appearance = 1,
        ];
        for change in changes {
            let mut k = key();
            change(&mut k);
            assert_eq!(c.decide(&k, 0.01, false), Some(RunReason::Changed), "{k:?}");
        }
    }

    /// Toggling the sidebar: the run's key still has the old zoom; once the
    /// page area shrank the fit-width zoom changed, so the run is stale and
    /// the next frame runs egui again (zoom % and thumb up to date).
    #[test]
    fn state_changed_after_a_run_makes_it_stale() {
        let mut c = UiCache::default();
        assert!(!c.is_stale(&key()), "nothing ran yet: `decide` says First");
        c.ran(key(), 0.0);
        assert!(!c.is_stale(&key()));
        let mut after = key();
        after.sidebar = true;
        after.zoom_bits = 0.8f64.to_bits();
        assert!(c.is_stale(&after));
        assert_eq!(c.decide(&after, 0.01, false), Some(RunReason::Changed));
        c.ran(after.clone(), 0.01);
        assert!(!c.is_stale(&after));
    }

    #[test]
    fn hud_is_throttled_and_scheduled() {
        let mut k = key();
        k.hud = true;
        let mut c = UiCache::default();
        c.ran(k.clone(), 1.0);
        assert_eq!(c.decide(&k, 1.1, false), None);
        assert_eq!(c.hud_refresh_at(&k), Some(1.0 + HUD_INTERVAL));
        assert_eq!(c.decide(&k, 1.0 + HUD_INTERVAL, false), Some(RunReason::Hud));
        assert_eq!(c.hud_refresh_at(&key()), None);
    }

    /// A switch of theme or language makes egui run exactly once; frames
    /// without a switch (scrolling) still skip it, and reading the theme or
    /// a text costs no allocation.
    #[test]
    fn theme_and_language_cost_nothing_per_frame() {
        use crate::l10n::{Lang, Text};
        let mut c = UiCache::default();
        let mut k = key();
        k.appearance = crate::theme::generation();
        c.ran(k.clone(), 0.0);
        // Scrolling: only the scrollbar quads change, no egui run.
        for i in 1..100 {
            let mut k2 = k.clone();
            k2.appearance = crate::theme::generation();
            assert_eq!(c.decide(&k2, i as f64 * 0.016, false), None);
        }
        let allocs = crate::l10n::tests::count_allocations(|| {
            let mut n = 0usize;
            for _ in 0..1000 {
                n += crate::theme::TEXT.r() as usize + crate::l10n::common::T::MenuOpen.get().len() + crate::theme::generation() as usize;
            }
            std::hint::black_box(n);
        });
        assert_eq!(allocs, 0, "theme colours and texts are read without allocating");
        // A switch: one run, then skipping again.
        let before = crate::l10n::lang();
        crate::l10n::set_lang(if before == Lang::En { Lang::Hr } else { Lang::En });
        let mut k3 = k.clone();
        k3.appearance = crate::theme::generation();
        assert_eq!(c.decide(&k3, 2.0, false), Some(RunReason::Changed));
        c.ran(k3.clone(), 2.0);
        assert_eq!(c.decide(&k3, 2.1, false), None);
        crate::l10n::set_lang(before);
    }

    #[test]
    fn pointer_events_inside_the_page_area_skip_egui() {
        assert!(!pointer_event_needs_egui(false, true, true, false));
        assert!(pointer_event_needs_egui(false, true, true, true), "egui holds the pointer");
        assert!(pointer_event_needs_egui(false, false, true, false), "entering the page area (unhover)");
        assert!(pointer_event_needs_egui(false, true, false, false), "leaving toward toolbar/scrollbar");
        assert!(pointer_event_needs_egui(false, false, false, false));
    }

    /// The start screen (no document) draws its cards and recent files in
    /// the page area: hovering in and out of them must run egui every time.
    #[test]
    fn pointer_events_on_the_start_screen_reach_egui() {
        assert!(pointer_event_needs_egui(true, true, true, false));
    }
}
