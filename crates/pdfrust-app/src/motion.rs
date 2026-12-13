//! Smooth, zero-idle-CPU animations and shared modern widget primitives.
//!
//! Every animation here requests frames ONLY while actively transitioning
//! (`0.0 < t < 1.0`). Once settled, nothing runs (0% idle CPU, preserving
//! `UiCache`). Animations snap immediately when disabled (screenshots or
//! Windows "Animation effects" off).

use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Color32, CornerRadius, FontId, Id, Pos2, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle, Ui, Vec2};

use crate::icons::{self, Icon};
use crate::theme::{
    self, ACCENT, ACCENT_FILL, ACCENT_SOFT, CHROME_BG, CHROME_EDGE, FIELD_EDGE, HOVER, PRESSED, TEXT, TEXT_DIM, TEXT_DISABLED, TEXT_STRONG,
};

/// Standard durations (seconds).
pub const HOVER_S: f32 = 0.15;
pub const TOGGLE_S: f32 = 0.19;
pub const PANEL_S: f32 = 0.235;
pub const FADE_S: f32 = 0.175;

#[cfg(not(test))]
static MOTION: AtomicBool = AtomicBool::new(true);

#[cfg(test)]
thread_local! {
    static MOTION: AtomicBool = const { AtomicBool::new(true) };
}

fn motion_cell<R>(f: impl FnOnce(&AtomicBool) -> R) -> R {
    #[cfg(test)]
    return MOTION.with(f);
    #[cfg(not(test))]
    f(&MOTION)
}

/// Turn UI motion on or off (off for screenshots and when Windows disables animations).
pub fn set_enabled(on: bool) {
    motion_cell(|m| m.store(on, Ordering::Relaxed));
}

#[inline]
pub fn enabled() -> bool {
    motion_cell(|m| m.load(Ordering::Relaxed))
}

pub fn mix(a: impl Into<Color32>, b: impl Into<Color32>, t: f32) -> Color32 {
    a.into().lerp_to_gamma(b.into(), t.clamp(0., 1.))
}

/// Store the last displayed position on reversal. Reapplying an easing
/// curve in the other direction to the old progress would jump mid-flight.
#[derive(Clone, Copy)]
struct Track {
    pass: u64,
    since: f64,
    start: f32,
    target: f32,
    value: f32,
}

impl Track {
    fn new(pass: u64, time: f64, value: f32) -> Self {
        Self { pass, since: time, start: value, target: value, value }
    }
    fn sample(&mut self, pass: u64, time: f64, goal: f32, duration: f32) -> f32 {
        if duration <= 0. || self.pass.saturating_add(1) < pass {
            *self = Self::new(pass, time, goal);
        } else if self.target != goal {
            self.since = time;
            self.start = self.value;
            self.target = goal;
        }
        self.pass = pass;
        if self.value != self.target {
            let t = (((time - self.since) as f32) / duration).clamp(0., 1.);
            self.value = if t >= 1. { goal } else { self.start + (goal - self.start) * (1. - (1. - t).powi(3)) };
        }
        self.value
    }
}

pub fn anim_f32(ui: &Ui, id: Id, goal: f32, secs: f32) -> f32 {
    let pass = ui.ctx().cumulative_pass_nr();
    let time = ui.input(|i| i.time);
    let secs = if enabled() { secs } else { 0. };
    let v = ui.data_mut(|d| d.get_temp_mut_or_insert_with(id.with("track"), || Track::new(pass, time, goal)).sample(pass, time, goal, secs));
    if v != goal {
        ui.ctx().request_repaint();
    }
    v
}

pub fn hover_t(ui: &Ui, id: Id, hot: bool) -> f32 {
    anim_f32(ui, id.with("hover"), hot as u8 as f32, HOVER_S)
}
pub fn toggle_t(ui: &Ui, id: Id, on: bool) -> f32 {
    anim_f32(ui, id.with("active"), on as u8 as f32, TOGGLE_S)
}
pub fn panel_t(ui: &Ui, id: Id, open: bool) -> f32 {
    anim_f32(ui, id.with("reveal"), open as u8 as f32, PANEL_S)
}
pub fn press(ui: &Ui, r: &Response) -> f32 {
    anim_f32(ui, r.id.with("down"), r.is_pointer_button_down_on() as u8 as f32, 0.095)
}

pub fn entrance(ui: &Ui, id: Id, duration: f32) -> f32 {
    if !enabled() {
        return 1.;
    }
    let pass = ui.ctx().cumulative_pass_nr();
    let (time, dt) = ui.input(|i| (i.time, i.predicted_dt));
    let start = ui.data_mut(|d| {
        let state = d.get_temp_mut_or_insert_with(id.with("entry"), || (pass, time));
        if state.0.saturating_add(1) < pass {
            state.1 = time;
        }
        state.0 = pass;
        state.1
    });
    let t = (((time - start) as f32 + dt * 0.5) / duration).clamp(0., 1.);
    if t < 1. {
        ui.ctx().request_repaint();
    }
    1. - (1. - t).powi(3)
}
pub fn fade_in(ui: &Ui, id: Id) -> f32 {
    entrance(ui, id, FADE_S)
}

const LOGO_64_PNG: &[u8] = include_bytes!("../assets/icon-64.png");

fn decode_png(bytes: &[u8]) -> Option<egui::ColorImage> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        _ => return None,
    };
    Some(egui::ColorImage::from_rgba_unmultiplied([info.width as usize, info.height as usize], &rgba))
}

/// One texture for the wordmark and the File button, including at 2x DPI.
fn brand_logo(ctx: &egui::Context) -> Option<TextureHandle> {
    let id = Id::unique("velor-brand-logo-64");
    if let Some(tex) = ctx.data(|d| d.get_temp::<TextureHandle>(id)) {
        return Some(tex);
    }
    let tex = ctx.load_texture("velor-logo-64", decode_png(LOGO_64_PNG)?, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    Some(tex)
}

pub fn brand_mark(ui: &Ui, r: Rect) {
    if let Some(texture) = brand_logo(ui.ctx()) {
        ui.painter().image(texture.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
    }
}

/// Named, keyboard accessible switch for persistent preferences.
pub fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let width = ui.available_width();
    let g = ui.painter().layout(label.into(), FontId::proportional(13.5), *TEXT, (width - 52.).max(40.));
    let (r, mut resp) = ui.allocate_exact_size(Vec2::new(width, g.size().y.max(26.)), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *on, label));
    let t = toggle_t(ui, resp.id, *on);
    let h = hover_t(ui, resp.id, resp.hovered() || resp.has_focus());
    let p = ui.painter();
    let center = r.left_center() + Vec2::new(18., 0.);
    let rail = Rect::from_center_size(center, Vec2::new(36., 20.));
    let bg = mix(mix(TEXT_DISABLED, TEXT_DIM, h), ACCENT_FILL, t);
    p.rect_filled(rail, 10, bg);
    if resp.has_focus() || theme::is_high_contrast() {
        p.rect_stroke(rail.expand(2.), 12, Stroke::new(1.2, *ACCENT), StrokeKind::Outside);
    }
    p.circle_filled(center + Vec2::new(16. * t - 8., 0.), 7.1 + h * 0.55, mix(CHROME_BG, theme::ON_ACCENT_FILL, t));
    p.galley(r.left_center() + Vec2::new(47., -g.size().y / 2.), g, *TEXT);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub struct Feedback {
    pub ink: Color32,
    pub scale: f32,
    pub warmth: f32,
}

/// A press compresses the drawing inside a fixed, keyboard-accessible target.
pub fn feedback(ui: &Ui, r: &Response, rect: Rect, selected: bool) -> Feedback {
    let hot = ui.is_enabled() && (r.hovered() || r.has_focus());
    let h = hover_t(ui, r.id, hot);
    let a = toggle_t(ui, r.id, selected);
    let down = press(ui, r);
    let p = ui.painter();
    let bg = mix(mix(HOVER.gamma_multiply(h), ACCENT_SOFT, a), PRESSED, down);
    let focus = r.has_focus() || theme::is_high_contrast() && (selected || hot);
    let edge = if focus { Stroke::new(1.5, *ACCENT) } else { Stroke::NONE };
    p.rect(rect.shrink(down * 1.3), 9, bg, edge, StrokeKind::Inside);
    let ink = if !ui.is_enabled() { *TEXT_DISABLED } else { mix(mix(TEXT, TEXT_STRONG, h), ACCENT, a) };
    Feedback { ink, scale: 1. + 0.065 * h - 0.18 * down, warmth: h }
}

pub fn icon_btn(ui: &mut Ui, icon: Icon, size: Vec2, selected: bool, tip: &str) -> Response {
    icon_btn_badge(ui, icon, size, selected, false, tip)
}

pub fn icon_btn_badge(ui: &mut Ui, icon: Icon, size: Vec2, selected: bool, badge: bool, tip: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let f = feedback(ui, &r, rect, selected);
        let side = (size.min_elem() * 0.59).clamp(12., 23.) * f.scale;
        icons::paint(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(side)), icon, f.ink);
        let mark = toggle_t(ui, r.id.with("dot"), badge);
        if mark > 0.01 {
            let c = rect.right_top() + Vec2::new(-5., 5.);
            ui.painter().circle_filled(c, 5. * mark, *CHROME_BG);
            ui.painter().circle_filled(c, 3.5 * mark, *ACCENT);
        }
    }
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, tip));
    r.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn ribbon_btn(ui: &mut Ui, icon: Icon, label: &str, selected: bool, dropdown: bool, tip: &str) -> Response {
    let g = ui.painter().layout_no_wrap(label.into(), theme::semibold(13.), Color32::PLACEHOLDER);
    let arrow = if dropdown { 16. } else { 0. };
    let w = if label.is_empty() { 34. } else { 43. + g.size().x };
    let (rect, r) = ui.allocate_exact_size(Vec2::new(w + arrow, 34.), Sense::click());
    if ui.is_rect_visible(rect) {
        let f = feedback(ui, &r, rect, selected);
        let ic = rect.left_center() + Vec2::new(17., 0.);
        icons::paint(ui.painter(), Rect::from_center_size(ic, Vec2::splat(18.5 * f.scale)), icon, f.ink);
        if !label.is_empty() {
            ui.painter().galley(rect.left_center() + Vec2::new(33., -g.size().y * 0.5), g, f.ink);
        }
        if dropdown {
            let arrow = rect.right_center() + Vec2::new(-13., 0.8 * f.warmth);
            icons::paint(ui.painter(), Rect::from_center_size(arrow, Vec2::splat(13.)), Icon::Caret, f.ink);
        }
    }
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, if tip.is_empty() { label } else { tip }));
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
    if tip.is_empty() {
        r
    } else {
        r.on_hover_text(tip)
    }
}

/// Shared moving selection for language, theme, scale and document settings.
pub fn segmented_pill<V: PartialEq + Copy>(ui: &mut Ui, salt: &str, current: V, options: &[(V, &str)]) -> Option<V> {
    let id = ui.next_auto_id().with(salt);
    let font = theme::semibold(12.5);
    let widths: Vec<_> =
        options.iter().map(|(_, label)| (ui.painter().layout_no_wrap(label.to_string(), font.clone(), *TEXT).size().x + 18.).max(40.)).collect();
    let (track, _) = ui.allocate_exact_size(Vec2::new(widths.iter().sum::<f32>() + 6., 32.), Sense::hover());
    ui.painter().rect_filled(track, 10, *HOVER);
    let mut left = track.left() + 3.;
    let rects: Vec<_> = widths
        .iter()
        .map(|&w| {
            let r = Rect::from_min_size(Pos2::new(left, track.top() + 3.), Vec2::new(w, 26.));
            left += w;
            r
        })
        .collect();
    if let Some(i) = options.iter().position(|(v, _)| *v == current) {
        let r = rects[i];
        let x = anim_f32(ui, id.with("left"), r.left() - track.left(), TOGGLE_S);
        let w = anim_f32(ui, id.with("width"), r.width(), TOGGLE_S);
        let thumb = Rect::from_min_size(Pos2::new(track.left() + x, r.top()), Vec2::new(w, 26.));
        let edge = if theme::is_high_contrast() { *ACCENT } else { *CHROME_EDGE };
        ui.painter().rect(thumb, 8, *CHROME_BG, Stroke::new(1., edge), StrokeKind::Inside);
    }
    let mut out = None;
    for (i, &(v, text)) in options.iter().enumerate() {
        let rect = rects[i];
        let r = ui.interact(rect, id.with(i), Sense::click());
        let h = hover_t(ui, r.id, r.hovered() || r.has_focus());
        let on = toggle_t(ui, r.id, current == v);
        let col = mix(mix(TEXT_DIM, TEXT_STRONG, h), ACCENT, on);
        ui.painter().text(rect.center() + Vec2::new(0., press(ui, &r)), egui::Align2::CENTER_CENTER, text, font.clone(), col);
        if r.has_focus() {
            ui.painter().rect_stroke(rect, 8, Stroke::new(1., *ACCENT), StrokeKind::Inside);
        }
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), current == v, text));
        if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && v != current {
            out = Some(v);
        }
    }
    out
}

/// Crisp hairline vertical divider for toolbars/ribbons.
pub fn v_divider(ui: &mut Ui, height: f32, pad_x: f32) {
    ui.add_space(pad_x);
    let (r, _) = ui.allocate_exact_size(Vec2::new(1.0, height), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::ZERO, *CHROME_EDGE);
    ui.add_space(pad_x);
}

/// Subtle keyboard shortcut chip (e.g. `Ctrl+K`).
pub fn paint_kbd(p: &egui::Painter, right_x: f32, center_y: f32, keys: &str) -> f32 {
    let g = p.layout_no_wrap(keys.to_owned(), FontId::proportional(11.0), *TEXT_DIM);
    let w = g.size().x + 12.0;
    let r = Rect::from_min_size(Pos2::new(right_x - w, center_y - 9.5), Vec2::new(w, 19.0));
    p.rect(r, CornerRadius::same(5), *CHROME_BG, Stroke::new(1.0, *FIELD_EDGE), StrokeKind::Inside);
    p.galley(Pos2::new(r.left() + 6.0, center_y - g.size().y * 0.5), g, *TEXT_DIM);
    w
}

pub fn zoom_slider(ui: &mut Ui, zoom_rel: f64, width: f32, tip: &str) -> Option<f64> {
    const MIN_Z: f64 = 0.25;
    const MAX_Z: f64 = 4.0;
    let to_t = |z: f64| -> f32 {
        let clamped = z.clamp(MIN_Z, MAX_Z);
        ((clamped / MIN_Z).ln() / (MAX_Z / MIN_Z).ln()) as f32
    };
    let from_t = |t: f32| -> f64 { MIN_Z * (MAX_Z / MIN_Z).powf(f64::from(t.clamp(0.0, 1.0))) };

    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click_and_drag());
    let enabled = ui.is_enabled();
    let hot = enabled && (resp.hovered() || resp.dragged() || resp.has_focus());
    let hover = hover_t(ui, resp.id.with("zsh"), hot);
    let pad = 6.0;
    let x0 = rect.left() + pad;
    let x1 = rect.right() - pad;
    let span = (x1 - x0).max(1.0);
    let mut out = None;
    let mut t = to_t(zoom_rel);
    if enabled {
        if resp.double_clicked() {
            out = Some(1.0);
            t = to_t(1.0);
        } else if (resp.dragged() || resp.clicked()) && resp.interact_pointer_pos().is_some() {
            let px = resp.interact_pointer_pos().unwrap().x;
            t = ((px - x0) / span).clamp(0.0, 1.0);
            let mut z = from_t(t);
            // Gentle magnetic snap near 100% (97%..103%) so returning to 100% feels effortless.
            if (z - 1.0).abs() < 0.03 {
                z = 1.0;
                t = to_t(1.0);
            }
            out = Some(z);
        }
    }
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let cy = rect.center().y;
        let track = Rect::from_min_max(Pos2::new(x0, cy - 1.5), Pos2::new(x1, cy + 1.5));
        p.rect_filled(track, CornerRadius::same(2), *FIELD_EDGE);
        // Subtle 100% tick mark on the track.
        let tick_x = x0 + span * to_t(1.0);
        p.line_segment([Pos2::new(tick_x, cy - 3.5), Pos2::new(tick_x, cy + 3.5)], Stroke::new(1.0, *TEXT_DISABLED));
        let kx = x0 + span * t;
        let active_track = Rect::from_min_max(Pos2::new(x0, cy - 1.5), Pos2::new(kx, cy + 1.5));
        p.rect_filled(active_track, CornerRadius::same(2), if enabled { *ACCENT } else { *TEXT_DISABLED });
        let r = 5.0 + 1.2 * hover;
        let knob_fill = if !enabled {
            *TEXT_DISABLED
        } else if resp.dragged() {
            *ACCENT_FILL
        } else {
            mix(*TEXT_STRONG, *ACCENT, 0.35 + 0.65 * hover)
        };
        p.circle_filled(Pos2::new(kx, cy), r, knob_fill);
        if enabled {
            p.circle_stroke(Pos2::new(kx, cy), r, Stroke::new(1.2, *CHROME_BG));
        }
    }
    resp.ctx.accesskit_node_builder(resp.id, |n| {
        n.set_role(egui::accesskit::Role::Slider);
        n.set_label(tip.to_owned());
        n.set_numeric_value((zoom_rel * 100.0).round());
        n.set_min_numeric_value(25.0);
        n.set_max_numeric_value(400.0);
    });
    resp.on_hover_text(tip);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reversed_tracks_keep_position_and_come_to_rest() {
        let mut t = Track::new(0, 0., 0.);
        assert_eq!(t.sample(1, 0., 1., 0.2), 0.);
        let mid = t.sample(2, 0.06, 1., 0.2);
        assert!(mid > 0.1 && mid < 0.98);
        assert_eq!(t.sample(3, 0.06, 0., 0.2), mid);
        assert!(t.sample(4, 0.1, 0., 0.2) < mid);
        assert_eq!(t.sample(5, 0.3, 0., 0.2), 0.);
        assert_eq!(t.sample(6, 0.31, 1., 0.), 1.);
        assert_eq!(t.sample(9, 0.32, 0., 0.2), 0.);
    }
}
