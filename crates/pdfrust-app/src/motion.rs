//! Smooth, zero-idle-CPU animations and shared modern widget primitives.
//!
//! Every animation here requests frames ONLY while actively transitioning
//! (`0.0 < t < 1.0`). Once settled, nothing runs (0% idle CPU, preserving
//! `UiCache`). Movement is a critically damped spring: it answers at once,
//! settles without a bounce, and a change of mind half way carries the speed
//! it had instead of starting over. Animations snap immediately when disabled (screenshots or
//! Windows "Animation effects" off).

use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Color32, CornerRadius, FontId, Id, Pos2, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle, Ui, Vec2};

use crate::icons::{self, Icon};
use crate::theme::{
    self, ACCENT, ACCENT_FILL, ACCENT_SOFT, CHROME_BG, CHROME_EDGE, FIELD_EDGE, HOVER, PRESSED, TEXT, TEXT_DIM, TEXT_DISABLED, TEXT_STRONG,
};

/// Standard durations (seconds).
pub const HOVER_S: f32 = 0.16;
pub const TOGGLE_S: f32 = 0.28;
pub const PANEL_S: f32 = 0.34;
pub const FADE_S: f32 = 0.2;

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

/// How many time constants of the spring fit in its duration. At the end
/// `(1 + STIFFNESS) * exp(-STIFFNESS)`, under 0.2 %, is left to go.
const STIFFNESS: f32 = 8.5;

/// A value on a critically damped spring. A new goal keeps the position and
/// the speed the value has at that moment.
#[derive(Clone, Copy)]
struct Track {
    pass: u64,
    since: f64,
    start: f32,
    /// Speed at `since`, per second.
    speed: f32,
    target: f32,
    value: f32,
}

impl Track {
    fn new(pass: u64, time: f64, value: f32) -> Self {
        Self { pass, since: time, start: value, speed: 0., target: value, value }
    }
    /// Position and speed `t` seconds after `since`.
    fn at(&self, t: f32, duration: f32) -> (f32, f32) {
        let omega = STIFFNESS / duration;
        let from = self.start - self.target;
        let push = self.speed + omega * from;
        let decay = (-omega * t).exp();
        let offset = (from + push * t) * decay;
        (self.target + offset, push * decay - omega * offset)
    }
    fn sample(&mut self, pass: u64, time: f64, goal: f32, duration: f32) -> f32 {
        if duration <= 0. || self.pass.saturating_add(1) < pass {
            *self = Self::new(pass, time, goal);
        } else if self.target != goal {
            let speed = if self.value == self.target { 0. } else { self.at((time - self.since) as f32, duration).1 };
            (self.since, self.start, self.speed, self.target) = (time, self.value, speed, goal);
        }
        self.pass = pass;
        if self.value != self.target {
            let t = (time - self.since) as f32;
            self.value = if t >= duration { goal } else { self.at(t, duration).0 };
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
    anim_f32(ui, id.with("hover"), hot as u8 as f32, HOVER_S).clamp(0., 1.)
}
pub fn toggle_t(ui: &Ui, id: Id, on: bool) -> f32 {
    anim_f32(ui, id.with("active"), on as u8 as f32, TOGGLE_S).clamp(0., 1.)
}
pub fn panel_t(ui: &Ui, id: Id, open: bool) -> f32 {
    anim_f32(ui, id.with("reveal"), open as u8 as f32, PANEL_S).clamp(0., 1.)
}
pub fn press(ui: &Ui, r: &Response) -> f32 {
    anim_f32(ui, r.id.with("down"), r.is_pointer_button_down_on() as u8 as f32, 0.12).clamp(0., 1.)
}

/// Seconds since `id` was first shown (this frame half over), asking for
/// frames until `until`. Shown again after a gap it starts over.
fn elapsed(ui: &Ui, id: Id, until: f32) -> f32 {
    if !enabled() {
        return until;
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
    let t = (time - start) as f32 + dt * 0.5;
    if t < until {
        ui.ctx().request_repaint();
    }
    t
}

fn ease_out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(4)
}

pub fn entrance(ui: &Ui, id: Id, duration: f32) -> f32 {
    ease_out(elapsed(ui, id, duration) / duration)
}

/// [`entrance`] of the `i`th of a row of things that arrive one after the
/// other. All of them have arrived after half a second.
pub fn entrance_nth(ui: &Ui, id: Id, i: usize) -> f32 {
    const EACH: f32 = 0.34;
    let delay = (i.min(8) as f32) * 0.02;
    ease_out((elapsed(ui, id, delay + EACH) - delay) / EACH)
}
pub fn fade_in(ui: &Ui, id: Id) -> f32 {
    entrance(ui, id, FADE_S)
}

const LOGO_64_PNG: &[u8] = include_bytes!("../assets/icon-64.png");

pub(crate) fn decode_png(bytes: &[u8]) -> Option<egui::ColorImage> {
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
    let g = ui.painter().layout(label.into(), FontId::proportional(theme::BODY), *TEXT, (width - 52.).max(40.));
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
    p.rect(rect.shrink(down), theme::RADIUS, bg, edge, StrokeKind::Inside);
    let ink = if !ui.is_enabled() { *TEXT_DISABLED } else { mix(mix(TEXT, TEXT_STRONG, h), ACCENT, a) };
    Feedback { ink, scale: 1. - 0.08 * down, warmth: h }
}

pub fn icon_btn(ui: &mut Ui, icon: Icon, size: Vec2, selected: bool, tip: &str) -> Response {
    icon_btn_badge(ui, icon, size, selected, false, tip)
}

pub fn icon_btn_badge(ui: &mut Ui, icon: Icon, size: Vec2, selected: bool, badge: bool, tip: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let f = feedback(ui, &r, rect, selected);
        let side = (size.min_elem() * 0.54).clamp(12., 20.) * f.scale;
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
    let g = ui.painter().layout_no_wrap(label.into(), FontId::proportional(theme::BODY), Color32::PLACEHOLDER);
    let arrow = if dropdown { 16. } else { 0. };
    let w = if label.is_empty() { 34. } else { 44. + g.size().x };
    let (rect, r) = ui.allocate_exact_size(Vec2::new(w + arrow, 32.), Sense::click());
    if ui.is_rect_visible(rect) {
        let f = feedback(ui, &r, rect, selected);
        let ic = rect.left_center() + Vec2::new(17., 0.);
        icons::paint(ui.painter(), Rect::from_center_size(ic, Vec2::splat(17. * f.scale)), icon, f.ink);
        if !label.is_empty() {
            ui.painter().galley(rect.left_center() + Vec2::new(33., -g.size().y * 0.5), g, f.ink);
        }
        if dropdown {
            let arrow = rect.right_center() + Vec2::new(-13., 1.2 * f.warmth);
            icons::paint(ui.painter(), Rect::from_center_size(arrow, Vec2::splat(11.)), Icon::Caret, f.ink);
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

/// The plate under the selected one of several choices: it lies on the
/// chrome like a sheet on the desk.
pub fn raised(p: &egui::Painter, r: Rect, radius: u8) {
    if theme::is_high_contrast() {
        p.rect(r, radius, *theme::CARD_BG, Stroke::new(1., *ACCENT), StrokeKind::Inside);
        return;
    }
    let shade = theme::SHADOW.gamma_multiply(0.75);
    p.add(egui::epaint::Shadow { offset: [0, 1], blur: 4, spread: 0, color: shade }.as_shape(r, radius));
    p.rect_filled(r, radius, if theme::is_light() { *theme::CARD_BG } else { mix(theme::CARD_BG, TEXT, 0.09) });
}

/// Shared moving selection for language, theme, scale and document settings.
pub fn segmented_pill<V: PartialEq + Copy>(ui: &mut Ui, salt: &str, current: V, options: &[(V, &str)]) -> Option<V> {
    let id = ui.next_auto_id().with(salt);
    let font = theme::semibold(theme::LABEL);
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
        raised(ui.painter(), thumb, 7);
    }
    let mut out = None;
    for (i, &(v, text)) in options.iter().enumerate() {
        let rect = rects[i];
        let r = ui.interact(rect, id.with(i), Sense::click());
        let h = hover_t(ui, r.id, r.hovered() || r.has_focus());
        let on = toggle_t(ui, r.id, current == v);
        let col = mix(mix(TEXT_DIM, TEXT, h), TEXT_STRONG, on);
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
    let g = p.layout_no_wrap(keys.to_owned(), FontId::proportional(theme::CAPTION), *TEXT_DIM);
    let w = g.size().x + 12.0;
    let r = Rect::from_min_size(Pos2::new(right_x - w, center_y - 9.5), Vec2::new(w, 19.0));
    p.rect(r, CornerRadius::same(5), *CHROME_BG, Stroke::new(1.0, *FIELD_EDGE), StrokeKind::Inside);
    p.galley(Pos2::new(r.left() + 6.0, center_y - g.size().y * 0.5), g, *TEXT_DIM);
    w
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

    #[test]
    fn a_track_settles_without_overshoot_or_a_last_jump() {
        let mut t = Track::new(0, 0., 0.);
        let mut last = 0.;
        for i in 1..=100u64 {
            let v = t.sample(i, i as f64 * 0.003, 1., 0.28);
            assert!((last..=1.).contains(&v), "{last} -> {v}");
            assert!(v - last < 0.2, "jump from {last} to {v}");
            last = v;
        }
        assert_eq!(last, 1.);
    }
}
