use vello::kurbo::{Point, Rect, Vec2};

/// What the user is looking at this frame. Built by the application every
/// frame and handed to the render engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewState {
    /// Document-space point (points) shown at the top-left viewport pixel.
    pub scroll: Point,
    /// Physical device pixels per point. `zoom == dpi_scale * 96/72` is 100 %.
    pub zoom: f64,
    /// Viewport size in physical pixels (the area pages are drawn into).
    pub viewport_px: (u32, u32),
    /// Top-left corner of the viewport inside the window surface, in physical
    /// pixels (non-zero when a toolbar or sidebar occupies part of the window).
    pub viewport_origin_px: (u32, u32),
    /// True while a zoom gesture/animation is in progress. The engine keeps
    /// compositing existing textures (scaled); it renders sharp tiles ahead
    /// at the scale the zoom is heading to (see `zoom_target`) and switches
    /// to exact-scale tiles when this turns false.
    pub zooming: bool,
    /// Where a zoom animation is heading: the zoom it ends at and the scroll
    /// position it ends with. Equal to `zoom` / `scroll` when nothing is
    /// animating (at rest, and during a pinch, whose end is not known).
    pub zoom_target: f64,
    pub scroll_target: Point,
    /// Current scroll velocity in document points per second, used to
    /// prefetch in the direction of travel. Zero when at rest.
    pub velocity: Vec2,
}

impl ViewState {
    /// The part of document space visible in the viewport.
    pub fn visible_doc_rect(&self) -> Rect {
        let w = self.viewport_px.0 as f64 / self.zoom;
        let h = self.viewport_px.1 as f64 / self.zoom;
        Rect::new(self.scroll.x, self.scroll.y, self.scroll.x + w, self.scroll.y + h)
    }

    /// Document space → viewport-relative physical pixels.
    pub fn doc_to_viewport(&self, p: Point) -> Point {
        Point::new((p.x - self.scroll.x) * self.zoom, (p.y - self.scroll.y) * self.zoom)
    }

    /// Viewport-relative physical pixels → document space.
    pub fn viewport_to_doc(&self, p: Point) -> Point {
        Point::new(p.x / self.zoom + self.scroll.x, p.y / self.zoom + self.scroll.y)
    }
}
