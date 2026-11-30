//! Viewport model: scroll position, zoom and their animations.
//!
//! Pure maths, no window-system or UI types, so it can be unit tested. All
//! time values are seconds on a monotonic clock chosen by the caller; all
//! screen values are physical pixels relative to the viewport's top-left
//! corner; all document values are points in `DocLayout` document space.

use std::sync::Arc;

use pdfrust_core::kurbo::{Point, Rect, Size, Vec2};
use pdfrust_core::{DocLayout, ViewState};

/// Time constant of the wheel / keyboard scroll smoothing (seconds).
pub const SCROLL_TAU: f64 = 0.065;
/// Time constant of the decay after a drag fling (seconds).
pub const FLING_TAU: f64 = 0.32;
/// Time constant of the zoom animation, in log-zoom space (seconds).
pub const ZOOM_TAU: f64 = 0.055;
/// `zooming` stays set for this long after the last zoom input (seconds).
pub const ZOOM_HOLD: f64 = 0.08;
/// One wheel notch scrolls this many logical pixels.
pub const NOTCH_LOGICAL_PX: f64 = 100.0;
/// Zoom range relative to 100 %.
pub const MIN_ZOOM_REL: f64 = 0.05;
pub const MAX_ZOOM_REL: f64 = 64.0;
/// Points per CSS-style logical pixel: 100 % zoom is 96/72 logical px per pt.
pub const PX_PER_PT_100: f64 = 96.0 / 72.0;

/// Below this distance (physical px) an animation snaps to its target.
const SNAP_PX: f64 = 0.15;
/// Longest time step used by the integrator; larger gaps are clamped.
const MAX_DT: f64 = 0.05;
/// Space kept above a page by go-to-page (points).
const PAGE_TOP_PAD: f64 = DocLayout::DEFAULT_GAP * 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    Width,
    Page,
}

#[derive(Debug, Clone, Copy)]
struct Anchor {
    /// Viewport-relative physical pixel that stays fixed during the zoom.
    screen: Point,
    /// Document point that is kept under `screen`.
    doc: Point,
}

#[derive(Debug, Clone)]
pub struct Viewport {
    layout: Option<Arc<DocLayout>>,
    extent: Size,
    /// Viewport size in physical pixels.
    size: (f64, f64),
    /// Physical pixels per logical pixel (window scale factor).
    scale_factor: f64,

    scroll: Vec2,
    target: Vec2,
    scroll_tau: f64,
    zoom: f64,
    zoom_target: f64,
    anchor: Option<Anchor>,

    fit: Option<Fit>,
    /// Fit height: the current page's height fills the view, kept on
    /// resizes like `fit`. (Not a `Fit` variant: code elsewhere matches
    /// `Fit` exhaustively and restores only width / page.) `fit` is `None`
    /// while it is on.
    fit_height: bool,
    /// Fit visible: this horizontal span of document space (the content of
    /// the pages in view, `app/views.rs`) fills the width, kept on resizes
    /// like `fit_height` (`fit` is `None` while it is on).
    fit_visible: Option<(f64, f64)>,
    /// Page by page (not continuous): the view stays on one row of pages
    /// (`row`, a page of it); paging, the wheel at the row's end and the
    /// arrow keys move to the next or previous row.
    paged: bool,
    row: usize,
    velocity: Vec2,
    prev_scroll: Vec2,
    last_time: f64,
    last_zoom_input: f64,
}

impl Viewport {
    pub fn new(scale_factor: f64) -> Self {
        let zoom = scale_factor * PX_PER_PT_100;
        Self {
            layout: None,
            extent: Size::ZERO,
            size: (1.0, 1.0),
            scale_factor,
            scroll: Vec2::ZERO,
            target: Vec2::ZERO,
            scroll_tau: SCROLL_TAU,
            zoom,
            zoom_target: zoom,
            anchor: None,
            fit: None,
            fit_height: false,
            fit_visible: None,
            paged: false,
            row: 0,
            velocity: Vec2::ZERO,
            prev_scroll: Vec2::ZERO,
            last_time: 0.0,
            last_zoom_input: f64::NEG_INFINITY,
        }
    }

    // ---------------------------------------------------------------- queries

    pub fn layout(&self) -> Option<&Arc<DocLayout>> {
        self.layout.as_ref()
    }
    pub fn scroll(&self) -> Vec2 {
        self.scroll
    }
    pub fn zoom(&self) -> f64 {
        self.zoom
    }
    /// The zoom the view is heading to (equal to `zoom` at rest).
    pub fn zoom_target(&self) -> f64 {
        self.zoom_target
    }
    /// Physical pixels per point at 100 %.
    pub fn base_zoom(&self) -> f64 {
        self.scale_factor * PX_PER_PT_100
    }
    /// Zoom relative to 100 % of the animation target, e.g. 1.25 for 125 %.
    pub fn zoom_relative(&self) -> f64 {
        self.zoom_target / self.base_zoom()
    }
    pub fn fit(&self) -> Option<Fit> {
        self.fit
    }
    /// Fit height is on (see [`Viewport::fit_height`]).
    #[allow(dead_code)] // for the zoom menu's check mark (ui.rs) and tests
    pub fn fits_height(&self) -> bool {
        self.fit_height
    }
    pub fn size(&self) -> (f64, f64) {
        self.size
    }
    /// Fit visible is on (see [`Viewport::fit_visible`]).
    pub fn fits_visible(&self) -> bool {
        self.fit_visible.is_some()
    }
    /// Page by page is on (see [`Viewport::set_paged`]).
    pub fn paged(&self) -> bool {
        self.paged
    }
    /// The row of pages shown page by page (document space, padded by half
    /// a gap above and below); `None` when the view is continuous.
    pub fn paged_rect(&self) -> Option<Rect> {
        let layout = self.layout.as_ref().filter(|_| self.paged)?;
        if layout.page_count() == 0 {
            return None;
        }
        let r = layout.row_rect(self.row.min(layout.page_count() - 1));
        Some(r.inflate(0.0, PAGE_TOP_PAD))
    }
    #[allow(dead_code)] // used by tests and kept as public model API
    pub fn velocity(&self) -> Vec2 {
        self.velocity
    }

    /// True while scroll or zoom is still moving or `zooming` is still held.
    pub fn is_animating(&self, now: f64) -> bool {
        self.is_moving() || self.is_zooming(now)
    }

    fn is_moving(&self) -> bool {
        self.anchor.is_some()
            || self.zoom != self.zoom_target
            || self.scroll != self.target
            || self.velocity != Vec2::ZERO
    }

    pub fn is_zooming(&self, now: f64) -> bool {
        self.anchor.is_some()
            || self.zoom != self.zoom_target
            || now - self.last_zoom_input < ZOOM_HOLD
    }

    /// Visible size in document points at zoom `z`.
    fn view_pts(&self, z: f64) -> Vec2 {
        Vec2::new(self.size.0 / z, self.size.1 / z)
    }

    /// Allowed scroll range on each axis at zoom `z`: `(min, max)`. When the
    /// document is smaller than the viewport, min == max and centres it.
    pub fn scroll_range(&self, z: f64) -> ((f64, f64), (f64, f64)) {
        let v = self.view_pts(z);
        let axis = |extent: f64, view: f64| {
            if extent <= view {
                let c = (extent - view) * 0.5;
                (c, c)
            } else {
                (0.0, extent - view)
            }
        };
        let y = match self.paged_rect() {
            // Page by page: only the row's own height scrolls.
            Some(r) => {
                let (lo, hi) = axis(r.height(), v.y);
                (r.y0 + lo, r.y0 + hi)
            }
            None => axis(self.extent.height, v.y),
        };
        (axis(self.extent.width, v.x), y)
    }

    fn clamp_at(&self, s: Vec2, z: f64) -> Vec2 {
        let ((x0, x1), (y0, y1)) = self.scroll_range(z);
        Vec2::new(s.x.clamp(x0, x1), s.y.clamp(y0, y1))
    }

    /// Page under the vertical centre of the viewport.
    pub fn current_page(&self) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        if self.paged && layout.page_count() > 0 {
            return Some(layout.row_pages(self.row.min(layout.page_count() - 1)).start);
        }
        layout.page_at(self.scroll.y + self.view_pts(self.zoom).y * 0.5)
    }

    /// Page by page: show the row of the page at document `y` from now on.
    fn follow(&mut self, y: f64) {
        if let (true, Some(l)) = (self.paged, &self.layout) {
            if let Some(p) = l.page_at(y) {
                self.row = p;
            }
        }
    }

    pub fn page_count(&self) -> usize {
        self.layout.as_ref().map_or(0, |l| l.page_count())
    }

    /// Document point under a viewport pixel.
    #[allow(dead_code)]
    pub fn screen_to_doc(&self, p: Point) -> Point {
        Point::new(self.scroll.x + p.x / self.zoom, self.scroll.y + p.y / self.zoom)
    }

    pub fn view_state(&self, origin_px: (u32, u32), now: f64) -> ViewState {
        ViewState {
            scroll: self.scroll.to_point(),
            zoom: self.zoom,
            viewport_px: (self.size.0.round() as u32, self.size.1.round() as u32),
            viewport_origin_px: origin_px,
            zooming: self.is_zooming(now),
            zoom_target: self.zoom_target,
            scroll_target: self.target.to_point(),
            velocity: self.velocity,
        }
    }

    // ---------------------------------------------------------- configuration

    /// Replace the document. `None` clears it.
    pub fn set_layout(&mut self, layout: Option<Arc<DocLayout>>) {
        self.extent = layout.as_ref().map_or(Size::ZERO, |l| l.extent());
        self.row = layout.as_ref().map_or(0, |l| self.row.min(l.page_count().saturating_sub(1)));
        self.layout = layout;
        self.anchor = None;
        self.zoom = self.zoom_target;
        self.velocity = Vec2::ZERO;
        self.scroll = self.clamp_at(self.scroll, self.zoom);
        self.target = self.scroll;
        self.prev_scroll = self.scroll;
    }

    /// Show a freshly opened document: fit width, at the top.
    pub fn reset_for_document(&mut self, layout: Arc<DocLayout>) {
        self.row = 0;
        self.set_layout(Some(layout));
        self.fit = Some(Fit::Width);
        self.fit_height = false;
        self.fit_visible = None;
        self.zoom = self.fit_width_zoom();
        self.zoom_target = self.zoom;
        self.scroll = self.clamp_at(Vec2::new(0.0, 0.0), self.zoom);
        self.target = self.scroll;
        self.prev_scroll = self.scroll;
    }

    pub fn set_size(&mut self, width_px: f64, height_px: f64) {
        let size = (width_px.max(1.0), height_px.max(1.0));
        if size == self.size {
            return;
        }
        self.size = size;
        match self.fit {
            Some(Fit::Width) => {
                let z = self.fit_width_zoom();
                self.finish_zoom_at(z);
            }
            Some(Fit::Page) => {
                let page = self.current_page();
                let z = self.fit_page_zoom(page.unwrap_or(0));
                self.finish_zoom_at(z);
                if let Some(p) = page {
                    self.go_to_page(p);
                }
            }
            None if self.fit_height => {
                let page = self.current_page();
                let z = self.fit_height_zoom(page.unwrap_or(0));
                self.finish_zoom_at(z);
                if let Some(p) = page {
                    self.go_to_page(p);
                }
            }
            None => {
                if let Some(span) = self.fit_visible {
                    let z = self.fit_span_zoom(span);
                    self.finish_zoom_at(z);
                    self.centre_span(span);
                }
            }
        }
        let moving = self.scroll != self.target;
        self.scroll = self.clamp_at(self.scroll, self.zoom);
        self.target = self.clamp_at(self.target, self.zoom_target);
        if !moving {
            // A resize is not motion: do not report velocity for it.
            self.target = self.scroll;
            self.prev_scroll = self.scroll;
        }
        if let Some(a) = &mut self.anchor {
            // Keep the anchor meaningful if the viewport shrank under it.
            a.screen.x = a.screen.x.min(size.0);
            a.screen.y = a.screen.y.min(size.1);
        }
    }

    /// The window moved to a monitor with a different DPI: keep the zoom
    /// percentage and the centre of the view.
    pub fn set_scale_factor(&mut self, scale_factor: f64) {
        if scale_factor == self.scale_factor || scale_factor <= 0.0 {
            return;
        }
        let ratio = scale_factor / self.scale_factor;
        self.scale_factor = scale_factor;
        self.zoom *= ratio;
        self.zoom_target *= ratio;
        self.anchor = None;
        self.zoom = self.zoom_target;
        self.scroll = self.clamp_at(self.scroll, self.zoom);
        self.target = self.scroll;
    }

    // ----------------------------------------------------------------- inputs

    /// Called by every input: restarts the integrator clock when coming to
    /// life from rest so the first frame does not jump.
    fn touch(&mut self, now: f64) {
        if !self.is_moving() {
            self.last_time = now;
            self.prev_scroll = self.scroll;
        }
    }

    /// Smooth scroll by `delta` physical pixels (wheel, keyboard).
    pub fn scroll_smooth(&mut self, delta_px: Vec2, now: f64) {
        self.touch(now);
        let d = delta_px / self.zoom;
        if self.flip(d.y, now) {
            return;
        }
        if let Some(mut a) = self.anchor {
            a.doc += d;
            self.anchor = Some(a);
            self.target = self.clamp_at(a.doc.to_vec2() - a.screen.to_vec2() / self.zoom_target, self.zoom_target);
            return;
        }
        // Continue from where the current animation is heading.
        self.scroll_tau = SCROLL_TAU;
        self.target = self.clamp_at(self.target + d, self.zoom);
    }

    /// Scroll by `delta_px` physical pixels without smoothing (touchpad
    /// pixel deltas, drag-to-pan). Cancels a running scroll animation.
    pub fn scroll_immediate(&mut self, delta_px: Vec2, now: f64) {
        self.touch(now);
        let d = delta_px / self.zoom;
        if let Some(mut a) = self.anchor {
            a.doc += d;
            self.anchor = Some(a);
            self.target = self.clamp_at(a.doc.to_vec2() - a.screen.to_vec2() / self.zoom_target, self.zoom_target);
            self.scroll = self.clamp_at(a.doc.to_vec2() - a.screen.to_vec2() / self.zoom, self.zoom);
            return;
        }
        self.scroll = self.clamp_at(self.scroll + d, self.zoom);
        self.target = self.scroll;
    }

    /// Continue moving with `velocity_px` (physical px/s, positive = the view
    /// moves down/right) and decay smoothly to rest, without overshoot.
    pub fn fling(&mut self, velocity_px: Vec2, now: f64) {
        if self.anchor.is_some() {
            return;
        }
        self.touch(now);
        let v = velocity_px / self.zoom;
        self.scroll_tau = FLING_TAU;
        self.target = self.clamp_at(self.scroll + v * FLING_TAU, self.zoom);
    }

    /// Stop any scroll motion where it is (e.g. a drag starts).
    pub fn stop(&mut self) {
        if self.anchor.is_none() {
            self.target = self.scroll;
        }
    }

    /// Set the vertical scroll position directly (scrollbar drag).
    pub fn set_scroll_y(&mut self, y: f64, now: f64) {
        self.touch(now);
        self.finish_zoom();
        self.scroll.y = y;
        self.scroll = self.clamp_at(self.scroll, self.zoom);
        self.target = self.scroll;
    }

    /// Set the horizontal scroll position directly (horizontal scrollbar).
    pub fn set_scroll_x(&mut self, x: f64, now: f64) {
        self.touch(now);
        self.finish_zoom();
        self.scroll.x = x;
        self.scroll = self.clamp_at(self.scroll, self.zoom);
        self.target = self.scroll;
    }

    /// Scroll so that document `y` is at the top; animated when close,
    /// instant when far away (so we do not stream every page in between).
    pub fn scroll_to_y(&mut self, y: f64, now: f64) {
        self.touch(now);
        self.finish_zoom();
        let half = self.view_pts(self.zoom).y * 0.5;
        self.follow(y + half);
        let t = self.clamp_at(Vec2::new(self.target.x, y), self.zoom);
        if (t.y - self.scroll.y).abs() * self.zoom > 3.0 * self.size.1 {
            self.scroll = t;
        }
        self.scroll_tau = SCROLL_TAU;
        self.target = t;
    }

    pub fn page_down(&mut self, now: f64) {
        self.scroll_smooth(Vec2::new(0.0, self.size.1 * 0.9), now);
    }
    pub fn page_up(&mut self, now: f64) {
        self.scroll_smooth(Vec2::new(0.0, -self.size.1 * 0.9), now);
    }

    /// Page by page: a move by `dy` points past the end (start) of the row,
    /// when the view is already there, shows the next row from its top (the
    /// previous one from its bottom). Returns whether it did.
    fn flip(&mut self, dy: f64, now: f64) -> bool {
        let Some(layout) = self.layout.clone().filter(|_| self.paged && dy != 0.0 && self.anchor.is_none()) else { return false };
        let n = layout.page_count();
        if n == 0 {
            return false;
        }
        let (_, (y0, y1)) = self.scroll_range(self.zoom);
        let rows = layout.row_pages(self.row.min(n - 1));
        let eps = 0.5 / self.zoom.max(1e-9);
        if dy > 0.0 && self.target.y >= y1 - eps && rows.end < n {
            self.go_to_page(rows.end);
            // From the top of the next row.
            let (_, (y0, _)) = self.scroll_range(self.zoom);
            self.scroll.y = y0;
        } else if dy < 0.0 && self.target.y <= y0 + eps && rows.start > 0 {
            self.go_to_page(layout.row_pages(rows.start - 1).start);
            // Coming back up: the end of the previous row.
            let (_, (_, y1)) = self.scroll_range(self.zoom);
            self.scroll.y = y1;
        } else {
            return false;
        }
        self.target = self.scroll;
        self.prev_scroll = self.scroll;
        self.last_time = now;
        true
    }

    /// Page by page (`true`) or continuous. The view stays on the page it
    /// shows (snapped into its row).
    pub fn set_paged(&mut self, on: bool) {
        if on == self.paged {
            return;
        }
        let page = self.current_page();
        self.paged = on;
        if let Some(p) = page {
            self.row = p;
        }
        self.finish_zoom();
        self.scroll = self.clamp_at(self.scroll, self.zoom);
        self.target = self.scroll;
        self.prev_scroll = self.scroll;
        self.velocity = Vec2::ZERO;
    }
    pub fn home(&mut self, now: f64) {
        self.scroll_to_y(-1e12, now);
    }
    pub fn end(&mut self, now: f64) {
        self.scroll_to_y(1e12, now);
    }

    /// Zoom by `factor` about `anchor_px` (viewport pixels), animated.
    pub fn zoom_by(&mut self, factor: f64, anchor_px: Point, now: f64) {
        let z = self.zoom_target * factor;
        self.zoom_to(z, anchor_px, true, now);
    }

    /// Zoom to the absolute `zoom` (physical px per point) about `anchor_px`.
    pub fn zoom_to(&mut self, zoom: f64, anchor_px: Point, animate: bool, now: f64) {
        self.touch(now);
        self.fit = None;
        self.fit_height = false;
        self.fit_visible = None;
        self.zoom_to_inner(zoom, anchor_px, animate, now);
    }

    fn zoom_to_inner(&mut self, zoom: f64, anchor_px: Point, animate: bool, now: f64) {
        let base = self.base_zoom();
        let zt = zoom.clamp(base * MIN_ZOOM_REL, base * MAX_ZOOM_REL);
        self.last_zoom_input = now;
        let screen = Point::new(anchor_px.x.clamp(0.0, self.size.0), anchor_px.y.clamp(0.0, self.size.1));
        let doc = match self.anchor {
            // Same anchor point: keep the document point it is pinned to, so
            // repeated wheel notches do not drift.
            Some(a) if (a.screen - screen).hypot() < 1.0 => a.doc,
            // The point that is under the cursor on screen right now. (Not
            // `target`: that is where the scroll will be at `zoom_target`,
            // and mixing it with the current zoom moved the anchor away from
            // the cursor by the cursor's distance from the corner times the
            // part of the zoom step still to go.)
            _ => Point::new(self.scroll.x + screen.x / self.zoom, self.scroll.y + screen.y / self.zoom),
        };
        self.zoom_target = zt;
        self.target = self.clamp_at(doc.to_vec2() - screen.to_vec2() / zt, zt);
        self.anchor = Some(Anchor { screen, doc });
        self.scroll_tau = SCROLL_TAU;
        if !animate {
            self.finish_zoom();
        } else {
            // The scroll follows the anchor from now on.
            self.scroll = self.clamp_at(doc.to_vec2() - screen.to_vec2() / self.zoom, self.zoom);
        }
    }

    /// Zoom about the viewport centre (keyboard, toolbar buttons).
    pub fn zoom_by_centre(&mut self, factor: f64, now: f64) {
        let c = self.centre();
        self.zoom_by(factor, c, now);
    }

    /// Set zoom as a fraction of 100 % (1.0 = 100 %), about the centre.
    pub fn set_zoom_relative(&mut self, rel: f64, animate: bool, now: f64) {
        let c = self.centre();
        self.zoom_to(rel * self.base_zoom(), c, animate, now);
    }

    fn centre(&self) -> Point {
        Point::new(self.size.0 * 0.5, self.size.1 * 0.5)
    }

    fn fit_width_zoom(&self) -> f64 {
        if self.extent.width <= 0.0 {
            return self.zoom_target;
        }
        let base = self.base_zoom();
        (self.size.0 / self.extent.width).clamp(base * MIN_ZOOM_REL, base * MAX_ZOOM_REL)
    }

    fn fit_page_zoom(&self, page: usize) -> f64 {
        let Some(layout) = &self.layout else { return self.zoom_target };
        if page >= layout.page_count() {
            return self.zoom_target;
        }
        // The whole row: both pages of a spread.
        let r = layout.row_rect(page);
        let pad = 2.0 * DocLayout::DEFAULT_GAP;
        let z = (self.size.0 / (r.width() + pad)).min(self.size.1 / (r.height() + pad));
        let base = self.base_zoom();
        z.clamp(base * MIN_ZOOM_REL, base * MAX_ZOOM_REL)
    }

    /// Zoom at which the document span `(x0, x1)` fills the width (a gap
    /// of room at either side).
    fn fit_span_zoom(&self, (x0, x1): (f64, f64)) -> f64 {
        let w = x1 - x0;
        if !(w > 0.0) {
            return self.zoom_target;
        }
        let base = self.base_zoom();
        (self.size.0 / (w + 2.0 * DocLayout::DEFAULT_GAP)).clamp(base * MIN_ZOOM_REL, base * MAX_ZOOM_REL)
    }

    /// Put the middle of the span in the middle of the view.
    fn centre_span(&mut self, (x0, x1): (f64, f64)) {
        let v = self.view_pts(self.zoom);
        self.scroll.x = (x0 + x1) * 0.5 - v.x * 0.5;
        self.scroll = self.clamp_at(self.scroll, self.zoom);
        self.target = self.scroll;
        self.prev_scroll = self.scroll;
    }

    /// Fit visible: the document span `span` (the union of what the pages
    /// in view show, in document space) fills the width of the view and is
    /// centred in it; the middle of the view stays on the same spot of the
    /// page (instant). Kept on resizes; any other zoom ends it.
    pub fn fit_visible(&mut self, span: (f64, f64), now: f64) {
        if self.layout.is_none() || !(span.1 > span.0) {
            return;
        }
        self.touch(now);
        let z = self.fit_span_zoom(span);
        self.last_zoom_input = now;
        self.finish_zoom_at(z);
        self.fit = None;
        self.fit_height = false;
        self.fit_visible = Some(span);
        self.centre_span(span);
    }

    fn fit_height_zoom(&self, page: usize) -> f64 {
        let Some(layout) = &self.layout else { return self.zoom_target };
        if page >= layout.page_count() {
            return self.zoom_target;
        }
        let r = layout.row_rect(page);
        let z = self.size.1 / (r.height() + 2.0 * DocLayout::DEFAULT_GAP);
        let base = self.base_zoom();
        z.clamp(base * MIN_ZOOM_REL, base * MAX_ZOOM_REL)
    }

    /// Fit the height of the current page (row) into the viewport, whatever
    /// its width, and show it whole (instant). Kept on resizes.
    pub fn fit_height(&mut self, now: f64) {
        let Some(page) = self.current_page() else { return };
        self.touch(now);
        let z = self.fit_height_zoom(page);
        self.last_zoom_input = now;
        self.finish_zoom_at(z);
        self.fit = None;
        self.fit_height = true;
        self.fit_visible = None;
        self.go_to_page(page);
    }

    /// Fit the document width into the viewport (animated, about the centre).
    pub fn fit_width(&mut self, now: f64) {
        if self.layout.is_none() {
            return;
        }
        self.touch(now);
        let z = self.fit_width_zoom();
        let c = self.centre();
        self.zoom_to_inner(z, c, true, now);
        self.fit = Some(Fit::Width);
        self.fit_height = false;
        self.fit_visible = None;
    }

    /// Fit the current page into the viewport and centre it (instant).
    pub fn fit_page(&mut self, now: f64) {
        let Some(page) = self.current_page() else { return };
        self.touch(now);
        let z = self.fit_page_zoom(page);
        self.last_zoom_input = now;
        self.finish_zoom_at(z);
        self.fit = Some(Fit::Page);
        self.fit_height = false;
        self.fit_visible = None;
        self.go_to_page(page);
    }

    /// Marquee zoom: the document rectangle `r` fills the view (the
    /// smaller of its two fits) and is centred in it (instant).
    pub fn zoom_to_rect(&mut self, r: Rect, now: f64) {
        if self.layout.is_none() || !(r.width() > 0.0 && r.height() > 0.0) {
            return;
        }
        self.touch(now);
        let z = (self.size.0 / r.width()).min(self.size.1 / r.height());
        self.last_zoom_input = now;
        self.anchor = None;
        self.finish_zoom_at(z);
        self.fit = None;
        self.fit_height = false;
        self.fit_visible = None;
        self.follow(r.center().y);
        let v = self.view_pts(self.zoom);
        self.scroll = self.clamp_at(Vec2::new(r.center().x - v.x * 0.5, r.center().y - v.y * 0.5), self.zoom);
        self.target = self.scroll;
        self.prev_scroll = self.scroll;
        self.velocity = Vec2::ZERO;
    }

    /// The view as it is now, to be put back exactly ([`Viewport::restore`]).
    pub fn memo(&self) -> ViewMemo {
        ViewMemo {
            scroll: self.target,
            zoom: self.zoom_target,
            fit: self.fit,
            fit_height: self.fit_height,
            fit_visible: self.fit_visible,
            paged: self.paged,
            row: self.row,
        }
    }

    /// Put back a view of [`Viewport::memo`] (the same layout). A fit is
    /// kept: it applies again when the size changes.
    pub fn restore(&mut self, m: &ViewMemo) {
        self.anchor = None;
        self.paged = m.paged;
        self.row = m.row;
        self.fit = m.fit;
        self.fit_height = m.fit_height;
        self.fit_visible = m.fit_visible;
        let base = self.base_zoom();
        self.zoom = m.zoom.clamp(base * MIN_ZOOM_REL, base * MAX_ZOOM_REL);
        self.zoom_target = self.zoom;
        self.scroll = self.clamp_at(m.scroll, self.zoom);
        self.target = self.scroll;
        self.prev_scroll = self.scroll;
        self.velocity = Vec2::ZERO;
    }

    /// Jump to page `index` (0-based). A page that fits the viewport height
    /// is centred, a taller one is shown from its top. Instant.
    pub fn go_to_page(&mut self, index: usize) {
        let Some(layout) = &self.layout else { return };
        if layout.page_count() == 0 {
            return;
        }
        // Vertically by its row (both pages of a spread are shown).
        let index = index.min(layout.page_count() - 1);
        let r = layout.row_rect(index);
        if self.paged {
            self.row = index;
        }
        self.finish_zoom();
        let view = self.view_pts(self.zoom);
        let y = if r.height() <= view.y {
            r.center().y - view.y * 0.5
        } else {
            r.y0 - PAGE_TOP_PAD
        };
        self.scroll = self.clamp_at(Vec2::new(self.scroll.x, y), self.zoom);
        self.target = self.scroll;
        self.prev_scroll = self.scroll;
        self.velocity = Vec2::ZERO;
    }

    /// Show the document laid out anew (its pages turned), instantly: the fit
    /// mode is kept (and applied to the new layout), and `centre` (a point of
    /// the new document space) is put in the middle of the view.
    pub fn relayout(&mut self, layout: Arc<DocLayout>, centre: Option<Point>, now: f64) {
        self.touch(now);
        // Fit visible was measured on the old layout: fit width meanwhile
        // (`app/views.rs` measures again).
        if self.fit_visible.take().is_some() {
            self.fit = Some(Fit::Width);
        }
        self.set_layout(Some(layout));
        let page = centre.and_then(|c| self.layout.as_ref()?.page_at(c.y));
        if let Some(p) = page.filter(|_| self.paged) {
            self.row = p;
        }
        let z = match self.fit {
            Some(Fit::Width) => self.fit_width_zoom(),
            Some(Fit::Page) => self.fit_page_zoom(page.unwrap_or(0)),
            None if self.fit_height => self.fit_height_zoom(page.unwrap_or(0)),
            None => self.zoom_target,
        };
        self.zoom = z;
        self.zoom_target = z;
        self.last_zoom_input = now;
        match (self.fit, centre) {
            (Some(Fit::Page), _) => self.go_to_page(page.unwrap_or(0)),
            (None, _) if self.fit_height => self.go_to_page(page.unwrap_or(0)),
            (_, Some(c)) => {
                let v = self.view_pts(z);
                self.scroll = self.clamp_at(Vec2::new(c.x - v.x * 0.5, c.y - v.y * 0.5), z);
            }
            _ => self.scroll = self.clamp_at(self.scroll, z),
        }
        self.target = self.scroll;
        self.prev_scroll = self.scroll;
        self.velocity = Vec2::ZERO;
    }

    /// Bring the document rectangle `r` into view (a search result): nothing
    /// moves while it is comfortably inside the view; otherwise it is put a
    /// little above the middle. Animated when close, instant when far away.
    pub fn reveal(&mut self, r: Rect, now: f64) {
        self.touch(now);
        self.finish_zoom();
        self.follow(r.center().y);
        let view = self.view_pts(self.zoom);
        let (mx, my) = (view.x * 0.06, view.y * 0.12);
        let mut t = self.target;
        if r.y0 < t.y + my || r.y1 > t.y + view.y - my {
            t.y = r.center().y - view.y * 0.4;
        }
        if r.x0 < t.x + mx || r.x1 > t.x + view.x - mx {
            t.x = r.center().x - view.x * 0.5;
        }
        let t = self.clamp_at(t, self.zoom);
        if (t - self.scroll).hypot() * self.zoom > 3.0 * self.size.1 {
            self.scroll = t;
            self.prev_scroll = t;
            self.velocity = Vec2::ZERO;
        }
        self.scroll_tau = SCROLL_TAU;
        self.target = t;
    }

    /// Jump to the page (the row of pages) after / before the current one.
    pub fn next_page(&mut self) {
        let Some(layout) = &self.layout else { return };
        if let Some(c) = self.current_page() {
            let next = layout.row_pages(c).end;
            if next < self.page_count() {
                self.go_to_page(next);
            }
        }
    }

    pub fn prev_page(&mut self) {
        let Some(layout) = &self.layout else { return };
        if let Some(c) = self.current_page() {
            let start = layout.row_pages(c).start;
            if start > 0 {
                let prev = layout.row_pages(start - 1).start;
                self.go_to_page(prev);
            }
        }
    }

    /// Whether the document is wider than the view (there is something to
    /// scroll sideways).
    pub fn can_scroll_x(&self) -> bool {
        let ((x0, x1), _) = self.scroll_range(self.zoom);
        x1 > x0
    }

    /// Complete a running zoom animation instantly.
    fn finish_zoom(&mut self) {
        let zt = self.zoom_target;
        self.finish_zoom_at(zt);
    }

    fn finish_zoom_at(&mut self, z: f64) {
        let base = self.base_zoom();
        let z = z.clamp(base * MIN_ZOOM_REL, base * MAX_ZOOM_REL);
        if let Some(a) = self.anchor.take() {
            self.zoom = z;
            self.scroll = self.clamp_at(a.doc.to_vec2() - a.screen.to_vec2() / z, z);
        } else if z != self.zoom {
            // Keep the centre of the view fixed.
            let c = self.centre().to_vec2();
            let doc_c = self.scroll + c / self.zoom;
            self.zoom = z;
            self.scroll = self.clamp_at(doc_c - c / z, z);
        }
        self.zoom = z;
        self.zoom_target = z;
        self.scroll = self.clamp_at(self.scroll, z);
        self.target = self.scroll;
    }

    // -------------------------------------------------------------- animation

    /// Advance animations to time `now`. Returns true while still animating.
    pub fn update(&mut self, now: f64) -> bool {
        let dt = (now - self.last_time).clamp(0.0, MAX_DT);
        self.last_time = now;

        if let Some(a) = self.anchor {
            let lz = self.zoom.ln();
            let lt = self.zoom_target.ln();
            let k = 1.0 - (-dt / ZOOM_TAU).exp();
            let nl = lz + (lt - lz) * k;
            let z = nl.exp();
            let remaining_px = (self.zoom_target - z).abs() / z * self.size.0.max(self.size.1);
            if remaining_px < SNAP_PX * 2.0 {
                self.zoom = self.zoom_target;
                self.anchor = None;
                self.scroll = self.target;
            } else {
                self.zoom = z;
                self.scroll = self.clamp_at(a.doc.to_vec2() - a.screen.to_vec2() / z, z);
            }
        } else if self.scroll != self.target {
            let k = 1.0 - (-dt / self.scroll_tau).exp();
            let d = self.target - self.scroll;
            if d.hypot() * self.zoom < SNAP_PX {
                self.scroll = self.target;
            } else {
                self.scroll += d * k;
            }
        }

        if dt > 0.0 {
            let raw = (self.scroll - self.prev_scroll) / dt;
            if raw == Vec2::ZERO && self.scroll == self.target && self.anchor.is_none() {
                self.velocity = Vec2::ZERO;
            } else {
                let a = 1.0 - (-dt / 0.03).exp();
                self.velocity += (raw - self.velocity) * a;
            }
            self.prev_scroll = self.scroll;
        }
        if self.scroll == self.target && self.anchor.is_none() {
            self.scroll_tau = SCROLL_TAU;
        }
        self.is_animating(now)
    }

    /// Logical pixels → physical pixels.
    pub fn logical(&self, px: f64) -> f64 {
        px * self.scale_factor
    }
}

/// A view to put back exactly (leaving presentation mode).
#[derive(Debug, Clone, PartialEq)]
pub struct ViewMemo {
    scroll: Vec2,
    zoom: f64,
    fit: Option<Fit>,
    fit_height: bool,
    fit_visible: Option<(f64, f64)>,
    paged: bool,
    row: usize,
}

#[cfg(test)]
mod workflow_tests {
    use super::*;

    fn vp(pages: usize) -> Viewport {
        let mut v = Viewport::new(1.0);
        v.set_size(1000.0, 800.0);
        v.reset_for_document(Arc::new(DocLayout::vertical((0..pages).map(|_| Size::new(612.0, 792.0)), DocLayout::DEFAULT_GAP, DocLayout::DEFAULT_MARGIN)));
        v
    }

    #[test]
    fn a_marquee_rectangle_fills_the_view() {
        let mut v = vp(3);
        let page = v.layout().unwrap().page_rect(1);
        let r = Rect::new(page.x0 + 100.0, page.y0 + 200.0, page.x0 + 300.0, page.y0 + 300.0);
        v.zoom_to_rect(r, 1.0);
        // 200 x 100 pt into 1000 x 800 px: 5 px/pt (the width decides).
        assert!((v.zoom() - 5.0).abs() < 1e-9 && v.fit().is_none());
        let c = v.screen_to_doc(Point::new(500.0, 400.0));
        assert!((c.x - r.center().x).abs() < 1e-6 && (c.y - r.center().y).abs() < 1e-6, "centred");
        assert_eq!(v.current_page(), Some(1));
        // Beyond the largest zoom: clamped.
        v.zoom_to_rect(Rect::new(r.x0, r.y0, r.x0 + 0.01, r.y0 + 0.01), 2.0);
        assert!((v.zoom_relative() - MAX_ZOOM_REL).abs() < 1e-9);
        v.zoom_to_rect(Rect::new(0.0, 0.0, 0.0, 10.0), 3.0);
        assert!((v.zoom_relative() - MAX_ZOOM_REL).abs() < 1e-9, "an empty rectangle changes nothing");
    }

    #[test]
    fn a_memo_puts_the_view_back() {
        let mut v = vp(5);
        v.set_zoom_relative(1.7, false, 1.0);
        v.go_to_page(3);
        let m = v.memo();
        let (scroll, zoom) = (v.scroll(), v.zoom());
        v.set_paged(true);
        v.fit_page(2.0);
        v.go_to_page(0);
        v.restore(&m);
        assert_eq!((v.scroll(), v.zoom(), v.fit(), v.paged()), (scroll, zoom, None, false));
        // A fit stays a fit (and follows the new size).
        v.fit_width(3.0);
        v.update(10.0);
        let m = v.memo();
        v.set_zoom_relative(3.0, false, 11.0);
        v.restore(&m);
        assert_eq!(v.fit(), Some(Fit::Width));
        v.set_size(500.0, 800.0);
        assert!((v.zoom() - 500.0 / v.layout().unwrap().extent().width).abs() < 1e-9);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(pages: usize) -> Arc<DocLayout> {
        Arc::new(DocLayout::vertical(
            (0..pages).map(|_| Size::new(612.0, 792.0)),
            DocLayout::DEFAULT_GAP,
            DocLayout::DEFAULT_MARGIN,
        ))
    }

    fn vp(pages: usize) -> Viewport {
        let mut v = Viewport::new(1.0);
        v.set_size(1000.0, 800.0);
        v.reset_for_document(layout(pages));
        v
    }

    fn run(v: &mut Viewport, from: f64, secs: f64, hz: f64) -> f64 {
        let n = (secs * hz).round() as usize;
        let mut t = from;
        for _ in 0..n {
            t += 1.0 / hz;
            v.update(t);
        }
        t
    }

    fn close(a: f64, b: f64, eps: f64) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn initial_view_is_fit_width_at_top() {
        let v = vp(10);
        let l = v.layout().unwrap();
        assert!(close(v.zoom() * l.extent().width, 1000.0, 1e-9));
        assert_eq!(v.scroll(), Vec2::ZERO);
        assert_eq!(v.fit(), Some(Fit::Width));
        assert_eq!(v.current_page(), Some(0));
    }

    #[test]
    fn zoom_keeps_anchor_point_fixed() {
        let mut v = vp(20);
        v.set_zoom_relative(2.0, false, 0.0);
        v.scroll_immediate(Vec2::new(0.0, 3000.0), 0.0);
        let anchor = Point::new(321.0, 456.0);
        let before = v.screen_to_doc(anchor);
        v.zoom_by(1.5, anchor, 0.0);
        // Every intermediate frame keeps the anchor (no clamping involved).
        let mut t = 0.0;
        for _ in 0..60 {
            t += 1.0 / 60.0;
            v.update(t);
            let p = v.screen_to_doc(anchor);
            assert!(close(p.x, before.x, 1e-6) && close(p.y, before.y, 1e-6), "{p:?} vs {before:?}");
        }
        assert!(!v.is_animating(t + 1.0));
        assert!(close(v.zoom(), 3.0 * v.base_zoom(), 1e-9));
        // Repeated notches at the same point do not drift either.
        for _ in 0..5 {
            v.zoom_by(1.1, anchor, t);
            t = run(&mut v, t, 0.02, 120.0);
        }
        t = run(&mut v, t, 1.0, 120.0);
        let p = v.screen_to_doc(anchor);
        assert!(close(p.x, before.x, 1e-6) && close(p.y, before.y, 1e-6));
        let _ = t;
    }

    /// Ctrl+wheel with a hand that is not perfectly still: every notch
    /// arrives while the previous one is still animating, a few pixels away.
    /// The point under the cursor must stay under the cursor.
    #[test]
    fn wheel_zoom_with_a_moving_cursor_stays_at_the_cursor() {
        for dir in [1.2, 1.0 / 1.2] {
            let mut v = vp(20);
            // Zoomed in far enough that the page stays wider than the view
            // (a narrower page is centred, which no anchor can override).
            v.set_zoom_relative(8.0, false, 0.0);
            v.scroll_immediate(Vec2::new(300.0, 6000.0), 0.0);
            // Far from the top-left corner, where the old error was largest.
            let mut cursor = Point::new(900.0, 700.0);
            let mut t = 0.0;
            for _ in 0..6 {
                let under = v.screen_to_doc(cursor);
                v.zoom_by(dir, cursor, t);
                // The notch itself must not move the view.
                let p = v.screen_to_doc(cursor);
                assert!(close(p.x, under.x, 1e-6) && close(p.y, under.y, 1e-6), "jump at the notch: {p:?} vs {under:?}");
                // Two frames later (mid-animation) the cursor has moved on.
                t = run(&mut v, t, 2.0 / 60.0, 60.0);
                let p = v.screen_to_doc(cursor);
                assert!(close(p.x, under.x, 1e-6) && close(p.y, under.y, 1e-6), "drift while animating");
                cursor += Vec2::new(-3.0, 2.0);
            }
            // One last notch, then the animation runs out with the cursor at
            // rest.
            let under = v.screen_to_doc(cursor);
            v.zoom_by(dir, cursor, t);
            t = run(&mut v, t, 1.0, 60.0);
            let p = v.screen_to_doc(cursor);
            assert!(close(p.x, under.x, 1e-6) && close(p.y, under.y, 1e-6));
            assert!(!v.is_animating(t + 1.0));
        }
    }

    #[test]
    fn two_page_rows_step_and_fit_as_one() {
        let mut v = Viewport::new(1.0);
        v.set_size(1000.0, 800.0);
        let spreads = Arc::new(DocLayout::spreads(
            (0..9).map(|_| Size::new(612.0, 792.0)),
            DocLayout::DEFAULT_GAP,
            DocLayout::DEFAULT_MARGIN,
            true,
        ));
        v.reset_for_document(spreads.clone());
        // Fit width shows both columns.
        assert!(close(v.zoom() * spreads.extent().width, 1000.0, 1e-9));
        assert_eq!(v.current_page(), Some(0));
        // Cover alone, then 1-2, 3-4, ...
        v.next_page();
        assert_eq!(v.current_page(), Some(1));
        v.next_page();
        assert_eq!(v.current_page(), Some(3));
        v.prev_page();
        assert_eq!(v.current_page(), Some(1));
        v.prev_page();
        assert_eq!(v.current_page(), Some(0));
        v.prev_page();
        assert_eq!(v.current_page(), Some(0), "nothing before the first");
        // Going to the right page of a pair shows the pair.
        v.go_to_page(4);
        assert_eq!(v.current_page(), Some(3));
        // Fit page fits the pair.
        v.fit_page(0.0);
        let r = spreads.row_rect(3);
        assert!(v.zoom() * r.width() <= 1000.0 + 1e-9 && v.zoom() * r.height() <= 800.0 + 1e-9);
        assert!(v.zoom() * r.width() > 900.0 || v.zoom() * r.height() > 700.0, "and is not smaller than needed");
    }

    #[test]
    fn relayout_keeps_the_fit_and_the_point_in_the_middle() {
        // Fit width on portrait pages, then the same pages turned (landscape).
        let mut v = vp(10);
        v.scroll_immediate(Vec2::new(0.0, 3000.0), 0.0);
        let turned = Arc::new(DocLayout::vertical(
            (0..10).map(|_| Size::new(792.0, 612.0)),
            DocLayout::DEFAULT_GAP,
            DocLayout::DEFAULT_MARGIN,
        ));
        let centre = Point::new(400.0, 2500.0);
        v.relayout(turned.clone(), Some(centre), 1.0);
        assert_eq!(v.fit(), Some(Fit::Width));
        assert!(close(v.zoom() * turned.extent().width, 1000.0, 1e-9), "fit width again");
        let mid = v.screen_to_doc(Point::new(500.0, 400.0));
        assert!(close(mid.y, centre.y, 1e-6), "{mid:?}");
        assert!(!v.is_animating(2.0));
        // A free zoom is kept.
        v.set_zoom_relative(2.0, false, 2.0);
        let z = v.zoom();
        v.relayout(layout(10), Some(Point::new(300.0, 4000.0)), 3.0);
        assert_eq!(v.fit(), None);
        assert!(close(v.zoom(), z, 1e-12));
        let mid = v.screen_to_doc(Point::new(500.0, 400.0));
        assert!(close(mid.x, 300.0, 1e-6) && close(mid.y, 4000.0, 1e-6), "{mid:?}");
        // Fit page: the page in the middle, whole.
        v.fit_page(4.0);
        v.relayout(turned.clone(), Some(Point::new(100.0, turned.page_rect(6).center().y)), 5.0);
        assert_eq!(v.current_page(), Some(6));
        let r = turned.page_rect(6);
        assert!(v.zoom() * r.width() <= 1000.0 + 1e-9 && v.zoom() * r.height() <= 800.0 + 1e-9);
    }

    #[test]
    fn reveal_moves_only_when_the_rectangle_is_not_comfortably_in_view() {
        let mut v = vp(20);
        v.set_zoom_relative(1.0, false, 0.0);
        v.scroll_immediate(Vec2::new(0.0, 2000.0), 0.0);
        let s0 = v.scroll();
        let view_h = v.size().1 / v.zoom();
        // In the middle of the view: nothing moves.
        let inside = Rect::new(100.0, s0.y + view_h * 0.5, 160.0, s0.y + view_h * 0.5 + 12.0);
        v.reveal(inside, 0.0);
        run(&mut v, 0.0, 0.5, 120.0);
        assert_eq!(v.scroll(), s0);
        // Just below the view: scrolls there smoothly, ends above the middle.
        let below = Rect::new(100.0, s0.y + view_h + 50.0, 160.0, s0.y + view_h + 62.0);
        v.reveal(below, 1.0);
        assert_eq!(v.scroll(), s0, "animated, not a jump");
        run(&mut v, 1.0, 1.0, 120.0);
        let top = v.scroll().y;
        assert!(below.y0 > top + view_h * 0.3 && below.y1 < top + view_h * 0.5, "{top} {below:?}");
        // Far away: instant.
        let far = Rect::new(100.0, 12_000.0, 160.0, 12_012.0);
        v.reveal(far, 3.0);
        assert!(far.y0 > v.scroll().y && far.y1 < v.scroll().y + view_h);
        // Clamped at the end of the document.
        let end = v.layout().unwrap().extent().height;
        v.reveal(Rect::new(0.0, end - 5.0, 10.0, end), 4.0);
        run(&mut v, 4.0, 1.0, 120.0);
        let (_, (_, y_max)) = v.scroll_range(v.zoom());
        assert!(close(v.scroll().y, y_max, 1e-6));
    }

    /// A zoom that starts while a wheel scroll is still gliding takes the
    /// point that is under the cursor at that moment.
    #[test]
    fn zoom_during_a_smooth_scroll_does_not_jump() {
        let mut v = vp(20);
        v.set_zoom_relative(2.0, false, 0.0);
        v.scroll_smooth(Vec2::new(0.0, 800.0), 0.0);
        let t = run(&mut v, 0.0, 0.03, 120.0);
        let cursor = Point::new(640.0, 300.0);
        let under = v.screen_to_doc(cursor);
        v.zoom_by(1.2, cursor, t);
        let p = v.screen_to_doc(cursor);
        assert!(close(p.x, under.x, 1e-6) && close(p.y, under.y, 1e-6));
        run(&mut v, t, 1.0, 120.0);
        let p = v.screen_to_doc(cursor);
        assert!(close(p.x, under.x, 1e-6) && close(p.y, under.y, 1e-6));
    }

    #[test]
    fn instant_zoom_keeps_anchor() {
        let mut v = vp(20);
        v.set_zoom_relative(2.0, false, 0.0);
        v.scroll_immediate(Vec2::new(100.0, 5000.0), 0.0);
        let anchor = Point::new(10.0, 700.0);
        let before = v.screen_to_doc(anchor);
        v.zoom_to(v.zoom() * 0.8, anchor, false, 0.0);
        let p = v.screen_to_doc(anchor);
        assert!(close(p.x, before.x, 1e-9) && close(p.y, before.y, 1e-9));
    }

    #[test]
    fn clamps_and_centres() {
        let mut v = vp(3);
        let l = v.layout().unwrap().clone();
        // Fit width: horizontally exactly fits, so x is 0.
        v.scroll_immediate(Vec2::new(-500.0, -500.0), 0.0);
        assert_eq!(v.scroll(), Vec2::ZERO);
        v.scroll_immediate(Vec2::new(0.0, 1e9), 0.0);
        let max_y = l.extent().height - 800.0 / v.zoom();
        assert!(close(v.scroll().y, max_y, 1e-9));
        // Zoomed far out: the document is smaller than the viewport on both
        // axes and is centred, with negative scroll.
        v.set_zoom_relative(0.05, false, 0.0);
        let z = v.zoom();
        let cx = (l.extent().width - 1000.0 / z) * 0.5;
        let cy = (l.extent().height - 800.0 / z) * 0.5;
        assert!(v.scroll().x < 0.0 && v.scroll().y < 0.0);
        assert!(close(v.scroll().x, cx, 1e-9) && close(v.scroll().y, cy, 1e-9));
        v.scroll_immediate(Vec2::new(300.0, 300.0), 0.0);
        assert!(close(v.scroll().x, cx, 1e-9) && close(v.scroll().y, cy, 1e-9));
        // Zoom range limits.
        v.set_zoom_relative(1e6, false, 0.0);
        assert!(close(v.zoom_relative(), MAX_ZOOM_REL, 1e-9));
        v.set_zoom_relative(1e-6, false, 0.0);
        assert!(close(v.zoom_relative(), MIN_ZOOM_REL, 1e-9));
    }

    #[test]
    fn smoothing_is_frame_rate_independent() {
        let mut results = Vec::new();
        for hz in [30.0, 60.0, 144.0, 240.0, 1000.0] {
            let mut v = vp(50);
            v.scroll_smooth(Vec2::new(0.0, 600.0), 0.0);
            run(&mut v, 0.0, 0.1, hz);
            let mid = v.scroll().y;
            let t = run(&mut v, 0.1, 1.0, hz);
            results.push((hz, mid, v.scroll().y, v.is_animating(t)));
        }
        let target = 600.0 / vp(50).zoom();
        for &(hz, mid, end, animating) in &results {
            assert!(close(mid, results[0].1, 0.02 * target), "{hz} Hz mid {mid} vs {}", results[0].1);
            assert!(close(end, target, 1e-9), "{hz} Hz did not converge: {end}");
            assert!(!animating);
            // No overshoot.
            assert!(mid <= target);
        }
    }

    #[test]
    fn zoom_animation_converges_independent_of_frame_rate() {
        let mut mids = Vec::new();
        for hz in [30.0, 60.0, 240.0] {
            let mut v = vp(10);
            v.set_zoom_relative(1.0, false, 0.0);
            v.zoom_by_centre(2.0, 0.0);
            run(&mut v, 0.0, 0.1, hz);
            mids.push(v.zoom());
            let t = run(&mut v, 0.1, 1.0, hz);
            assert!(close(v.zoom(), 2.0 * v.base_zoom(), 1e-12));
            assert!(!v.is_zooming(t));
        }
        assert!(close(mids[0], mids[2], mids[2] * 1e-9), "{mids:?}");
    }

    #[test]
    fn zooming_flag_held_after_input() {
        let mut v = vp(10);
        v.zoom_to(v.zoom() * 1.01, Point::new(10.0, 10.0), false, 1.0);
        assert!(v.is_zooming(1.0));
        assert!(v.view_state((0, 0), 1.05).zooming);
        assert!(!v.view_state((0, 0), 1.0 + ZOOM_HOLD + 0.001).zooming);
    }

    #[test]
    fn velocity_reported_and_zero_at_rest() {
        let mut v = vp(50);
        v.scroll_smooth(Vec2::new(0.0, 2000.0), 0.0);
        run(&mut v, 0.0, 0.05, 120.0);
        assert!(v.velocity().y > 100.0, "{:?}", v.velocity());
        let t = run(&mut v, 0.05, 2.0, 120.0);
        v.update(t + 0.01);
        assert_eq!(v.velocity(), Vec2::ZERO);
    }

    #[test]
    fn fling_decays_without_overshoot() {
        let mut v = vp(50);
        v.scroll_immediate(Vec2::new(0.0, 2000.0), 0.0);
        v.fling(Vec2::new(0.0, 3000.0), 0.0);
        let start = v.scroll().y;
        let end_expected = start + 3000.0 / v.zoom() * FLING_TAU;
        let mut t = 0.0;
        let mut last = start;
        for _ in 0..600 {
            t += 1.0 / 120.0;
            v.update(t);
            assert!(v.scroll().y >= last && v.scroll().y <= end_expected + 1e-9);
            last = v.scroll().y;
        }
        assert!(close(last, end_expected, 1e-9));
    }

    #[test]
    fn fit_modes() {
        let mut v = Viewport::new(1.5);
        v.set_size(1200.0, 900.0);
        let l = Arc::new(DocLayout::vertical(
            [Size::new(612.0, 792.0), Size::new(842.0, 595.0), Size::new(612.0, 792.0)],
            DocLayout::DEFAULT_GAP,
            DocLayout::DEFAULT_MARGIN,
        ));
        v.reset_for_document(l.clone());
        assert!(close(v.zoom(), 1200.0 / l.extent().width, 1e-12));

        v.go_to_page(1);
        assert_eq!(v.current_page(), Some(1));
        v.fit_page(0.0);
        let r = l.page_rect(1);
        let pad = 2.0 * DocLayout::DEFAULT_GAP;
        let z = (1200.0 / (r.width() + pad)).min(900.0 / (r.height() + pad));
        assert!(close(v.zoom(), z, 1e-12));
        assert_eq!(v.fit(), Some(Fit::Page));
        assert_eq!(v.current_page(), Some(1));
        // Page fully visible and centred.
        let vis_top = v.scroll().y;
        let vis_bottom = vis_top + 900.0 / v.zoom();
        assert!(vis_top <= r.y0 && vis_bottom >= r.y1);
        assert!(close((vis_top + vis_bottom) * 0.5, r.center().y, 1e-9));

        // Fit width animates back and survives a resize.
        v.fit_width(1.0);
        run(&mut v, 1.0, 1.0, 60.0);
        assert!(close(v.zoom(), 1200.0 / l.extent().width, 1e-9));
        v.set_size(800.0, 900.0);
        assert!(close(v.zoom(), 800.0 / l.extent().width, 1e-9));
        // Manual zoom leaves fit mode.
        v.zoom_by_centre(1.1, 3.0);
        assert_eq!(v.fit(), None);
    }

    #[test]
    fn go_to_page() {
        let mut v = vp(100);
        let l = v.layout().unwrap().clone();
        for p in [0, 1, 37, 98, 99] {
            v.go_to_page(p);
            assert_eq!(v.current_page(), Some(p), "page {p}");
        }
        // Zoomed in: the page is taller than the viewport, so its top is shown.
        v.set_zoom_relative(4.0, false, 0.0);
        v.go_to_page(42);
        let r = l.page_rect(42);
        assert!(close(v.scroll().y, r.y0 - PAGE_TOP_PAD, 1e-9));
        assert_eq!(v.current_page(), Some(42));
        // Out of range clamps to the last page.
        v.go_to_page(1000);
        assert_eq!(v.current_page(), Some(99));
        assert!(!v.is_animating(10.0));
    }

    #[test]
    fn far_scroll_to_is_instant_near_is_animated() {
        let mut v = vp(100);
        v.end(0.0);
        let max_y = v.scroll_range(v.zoom()).1 .1;
        assert!(close(v.scroll().y, max_y, 1e-9));
        v.scroll_to_y(max_y - 100.0, 0.0);
        assert!(close(v.scroll().y, max_y, 1e-9));
        assert!(v.is_animating(0.0));
        run(&mut v, 0.0, 1.0, 60.0);
        assert!(close(v.scroll().y, max_y - 100.0, 1e-9));
        v.home(2.0);
        assert_eq!(v.scroll().y, 0.0);
    }

    #[test]
    fn scroll_during_zoom_is_kept() {
        let mut v = vp(50);
        v.set_zoom_relative(1.0, false, 0.0);
        v.scroll_immediate(Vec2::new(0.0, 5000.0), 0.0);
        let anchor = Point::new(500.0, 400.0);
        v.zoom_by(2.0, anchor, 0.0);
        run(&mut v, 0.0, 0.02, 120.0);
        let before = v.screen_to_doc(anchor);
        v.scroll_immediate(Vec2::new(0.0, 100.0), 0.02);
        let after = v.screen_to_doc(anchor);
        assert!(close(after.y - before.y, 100.0 / v.zoom(), 1e-6));
        run(&mut v, 0.02, 1.0, 120.0);
        assert!(!v.is_animating(2.0));
    }

    #[test]
    fn fit_height_fills_the_height_and_survives_resizes() {
        let mut v = vp(10);
        v.go_to_page(3);
        v.fit_height(0.0);
        assert!(v.fits_height() && v.fit().is_none());
        let pad = 2.0 * DocLayout::DEFAULT_GAP;
        assert!(close(v.zoom(), 800.0 / (792.0 + pad), 1e-9));
        assert_eq!(v.current_page(), Some(3));
        // A wider window keeps the height fitted (and the page).
        v.set_size(1600.0, 600.0);
        assert!(close(v.zoom(), 600.0 / (792.0 + pad), 1e-9));
        assert_eq!(v.current_page(), Some(3));
        // Zooming by hand or another fit ends it.
        v.zoom_by_centre(1.25, 1.0);
        assert!(!v.fits_height());
        v.fit_height(2.0);
        v.fit_width(3.0);
        assert!(!v.fits_height() && v.fit() == Some(Fit::Width));
    }

    #[test]
    fn horizontal_scroll_is_set_and_clamped() {
        let mut v = vp(3);
        v.set_zoom_relative(3.0, false, 0.0);
        assert!(v.can_scroll_x());
        let ((x0, x1), _) = v.scroll_range(v.zoom());
        v.set_scroll_x(1e9, 0.0);
        assert_eq!(v.scroll().x, x1);
        v.set_scroll_x(-1e9, 0.0);
        assert_eq!(v.scroll().x, x0);
        assert!(!v.is_animating(0.5));
    }

    #[test]
    fn fit_visible_fills_the_width_with_the_span_and_keeps_it() {
        let mut v = vp(4);
        v.go_to_page(2);
        // Content from x 112 to 412 of the document (300 pt wide).
        v.fit_visible((112.0, 412.0), 0.0);
        assert!(v.fits_visible() && v.fit().is_none());
        let pad = 2.0 * DocLayout::DEFAULT_GAP;
        assert!(close(v.zoom(), 1000.0 / (300.0 + pad), 1e-9));
        // Centred: the middle of the span in the middle of the view.
        let mid = v.screen_to_doc(Point::new(500.0, 400.0));
        assert!(close(mid.x, 262.0, 1e-6), "{mid:?}");
        assert_eq!(v.current_page(), Some(2));
        // A resize keeps it fitted.
        v.set_size(1300.0, 800.0);
        assert!(close(v.zoom(), 1300.0 / (300.0 + pad), 1e-9));
        // Another zoom or fit ends it; an empty span does nothing.
        v.zoom_by_centre(1.1, 1.0);
        assert!(!v.fits_visible());
        v.fit_visible((5.0, 5.0), 2.0);
        assert!(!v.fits_visible());
        v.fit_visible((112.0, 412.0), 3.0);
        v.fit_width(4.0);
        assert!(!v.fits_visible() && v.fit() == Some(Fit::Width));
    }

    #[test]
    fn page_by_page_stays_on_a_page_and_flips_at_its_ends() {
        let mut v = vp(5);
        // Fit page: the whole page in view, nothing to scroll within it.
        v.go_to_page(1);
        v.fit_page(0.0);
        v.set_paged(true);
        assert!(v.paged());
        assert_eq!(v.current_page(), Some(1));
        let (_, (y0, y1)) = v.scroll_range(v.zoom());
        assert!(close(y0, y1, 1e-9), "one position only");
        // The wheel at the end shows the next page, back up the previous one.
        v.scroll_smooth(Vec2::new(0.0, 100.0), 0.0);
        assert_eq!(v.current_page(), Some(2));
        v.scroll_smooth(Vec2::new(0.0, -100.0), 0.1);
        assert_eq!(v.current_page(), Some(1));
        v.page_down(0.2);
        v.page_down(0.3);
        assert_eq!(v.current_page(), Some(3));
        v.next_page();
        assert_eq!(v.current_page(), Some(4));
        // At the last page nothing flips further.
        v.page_down(0.4);
        assert_eq!(v.current_page(), Some(4));
        v.home(0.5);
        assert_eq!(v.current_page(), Some(0));
        v.end(0.6);
        assert_eq!(v.current_page(), Some(4));
        // Zoomed in: the page scrolls within itself first, then flips.
        v.go_to_page(1);
        v.set_zoom_relative(4.0, false, 1.0);
        let (_, (y0, y1)) = v.scroll_range(v.zoom());
        let r = v.layout().unwrap().page_rect(1);
        assert!(y0 < y1 && y0 >= r.y0 - DocLayout::DEFAULT_GAP && y1 <= r.y1);
        v.page_down(1.1);
        assert_eq!(v.current_page(), Some(1), "still inside page 2");
        for i in 0..40 {
            v.page_down(1.2 + i as f64 * 0.01);
            run(&mut v, 1.2 + i as f64 * 0.01, 0.01, 1000.0);
        }
        assert!(v.current_page().unwrap() > 1, "paged on at the end");
        // Continuous again: the whole document scrolls.
        v.set_paged(false);
        let (_, (_, y1)) = v.scroll_range(v.zoom());
        assert!(y1 > v.layout().unwrap().page_rect(3).y0);
    }
}
