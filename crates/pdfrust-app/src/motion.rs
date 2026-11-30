//! Smooth, zero-idle-CPU animations and shared modern widget primitives.
//!
//! Every animation here requests frames ONLY while actively transitioning
//! (`0.0 < t < 1.0`). Once settled, nothing runs (0% idle CPU, preserving
//! `UiCache`). Animations snap immediately when disabled (screenshots or
//! Windows "Animation effects" off).

use std::sync::atomic::{AtomicBool, Ordering};

use egui::{
    Color32, CornerRadius, FontId, Id, Pos2, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle, Ui, Vec2,
};

use crate::icons::{self, Icon};
use crate::theme::{
    self, ACCENT, ACCENT_FILL, ACCENT_SOFT, CARD_BG, CARD_EDGE, CHROME_BG, CHROME_EDGE, FIELD_BG, FIELD_EDGE, HOVER,
    HOVER_EDGE, ON_ACCENT_FILL, PRESSED, RADIUS, RADIUS_SM, SURFACE_BG, TEXT, TEXT_DIM, TEXT_DISABLED, TEXT_STRONG,
};

/// Standard durations (seconds).
pub const HOVER_S: f32 = 0.085;
pub const TOGGLE_S: f32 = 0.14;
pub const PANEL_S: f32 = 0.18;
pub const FADE_S: f32 = 0.11;
pub const SLIDE_S: f32 = 0.16;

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

/// Cubic ease-out: responsive start, gentle settle.
#[inline]
pub fn ease_out_cubic(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

/// Ease-out in both directions (opening and closing start immediately and settle softly).
#[inline]
pub fn ease_bi(raw: f32, opening: bool) -> f32 {
    if opening { ease_out_cubic(raw) } else { 1.0 - ease_out_cubic(1.0 - raw) }
}

/// Smooth gamma-space colour blend from `a` to `b` by `t` in `0..=1`.
#[inline]
pub fn mix(a: impl Into<Color32>, b: impl Into<Color32>, t: f32) -> Color32 {
    a.into().lerp_to_gamma(b.into(), t.clamp(0.0, 1.0))
}

/// First-frame-safe boolean animation. If `id` was not visible on the previous
/// pass (or motion is off), snaps immediately to `on` without replaying an old
/// transition.
pub fn anim_bool(ui: &Ui, id: Id, on: bool, secs: f32) -> f32 {
    let pass = ui.ctx().cumulative_pass_nr();
    let seen = id.with("velor-seen");
    let shown_before = ui.data_mut(|d| {
        let last = d.get_temp::<u64>(seen);
        d.insert_temp(seen, pass);
        last.is_some_and(|l| l.saturating_add(1) >= pass)
    });
    let dur = if shown_before && enabled() { secs } else { 0.0 };
    ui.ctx().animate_bool_with_time(id, on, dur)
}

/// Smooth eased hover factor (`0.0..=1.0`).
pub fn hover_t(ui: &Ui, id: Id, hot: bool) -> f32 {
    ease_bi(anim_bool(ui, id.with("velor-hov"), hot, HOVER_S), hot)
}

/// Smooth eased toggle factor (`0.0..=1.0`).
pub fn toggle_t(ui: &Ui, id: Id, on: bool) -> f32 {
    ease_bi(anim_bool(ui, id.with("velor-tog"), on, TOGGLE_S), on)
}

/// Smooth eased panel reveal factor (`0.0..=1.0`), returning `(eased_t, raw)`.
pub fn panel_t(ui: &Ui, id: Id, open: bool) -> (f32, f32) {
    let raw = anim_bool(ui, id.with("velor-pnl"), open, PANEL_S);
    (ease_bi(raw, open), raw)
}

/// Smooth opacity fade-in (`0.0..=1.0`) when a popup or overlay appears.
pub fn fade_in(ui: &Ui, id: Id) -> f32 {
    let key = id.with("velor-fade");
    let pass = ui.ctx().cumulative_pass_nr();
    let (now, half_frame) = ui.input(|i| (i.time, i.predicted_dt * 0.5));
    let since = ui.data_mut(|d| {
        let since = match d.get_temp::<(u64, f64)>(key) {
            Some((last, since)) if last.saturating_add(1) >= pass => since,
            _ => now,
        };
        d.insert_temp(key, (pass, since));
        since
    });
    if !enabled() {
        return 1.0;
    }
    let x = (((now - since) as f32 + half_frame) / FADE_S).clamp(0.0, 1.0);
    if x < 1.0 {
        ui.ctx().request_repaint();
    }
    ease_out_cubic(x)
}

/// Smooth scalar interpolation toward `target` over `secs`, snapping on first
/// appearance or when motion is off, and stopping repaints once settled.
pub fn anim_f32(ui: &Ui, id: Id, target: f32, secs: f32) -> f32 {
    let pass = ui.ctx().cumulative_pass_nr();
    let seen = id.with("velor-f32-seen");
    let shown_before = ui.data_mut(|d| {
        let last = d.get_temp::<u64>(seen);
        d.insert_temp(seen, pass);
        last.is_some_and(|l| l.saturating_add(1) >= pass)
    });
    let dur = if shown_before && enabled() { secs } else { 0.0 };
    ui.ctx().animate_value_with_time(id, target, dur)
}

// ------------------------------------------------------------ brand asset

const LOGO_64_PNG: &[u8] = include_bytes!("../assets/icon-64.png");
const LOGO_128_PNG: &[u8] = include_bytes!("../assets/icon-128.png");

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

/// Cached GPU texture for Velor's Ember icon (`large`: 128px, else 64px).
pub fn brand_logo(ctx: &egui::Context, large: bool) -> Option<TextureHandle> {
    let id = Id::unique(if large { "velor-brand-logo-128" } else { "velor-brand-logo-64" });
    if let Some(tex) = ctx.data(|d| d.get_temp::<TextureHandle>(id)) {
        return Some(tex);
    }
    let img = decode_png(if large { LOGO_128_PNG } else { LOGO_64_PNG })?;
    let tex = ctx.load_texture(
        if large { "velor-logo-128" } else { "velor-logo-64" },
        img,
        egui::TextureOptions::LINEAR,
    );
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    Some(tex)
}

// ------------------------------------------------------------ shared widgets

/// Crisp modern icon button with animated hover/active states and optional
/// accent badge dot (e.g. unsaved indicator on Save).
pub fn icon_btn(ui: &mut Ui, icon: Icon, size: Vec2, selected: bool, tip: &str) -> Response {
    icon_btn_badge(ui, icon, size, selected, false, tip)
}

/// Icon button with optional top-right accent dot badge.
pub fn icon_btn_badge(ui: &mut Ui, icon: Icon, size: Vec2, selected: bool, badge: bool, tip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    let hot = enabled && (resp.hovered() || resp.has_focus());
    let pressed = enabled && resp.is_pointer_button_down_on();
    let hov = hover_t(ui, resp.id, hot);
    let sel = toggle_t(ui, resp.id, selected);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hc = theme::is_high_contrast();
        let fill = if !enabled {
            Color32::TRANSPARENT
        } else if pressed {
            if selected { mix(ACCENT_SOFT, ACCENT, 0.20) } else { *PRESSED }
        } else {
            let hover_fill = HOVER.gamma_multiply(hov);
            let sel_fill = mix(ACCENT_SOFT, ACCENT, 0.08 * hov);
            mix(hover_fill, sel_fill, sel)
        };
        let stroke = if !enabled {
            Stroke::NONE
        } else if hc && selected {
            Stroke::new(1.0, *ACCENT)
        } else if hc && (hot || pressed) {
            Stroke::new(1.0, *HOVER_EDGE)
        } else {
            Stroke::NONE
        };
        if fill.a() > 0 || stroke != Stroke::NONE {
            p.rect(rect, CornerRadius::same(RADIUS), fill, stroke, StrokeKind::Inside);
        }
        let color = if !enabled {
            *TEXT_DISABLED
        } else {
            mix(mix(TEXT, TEXT_STRONG, hov), ACCENT, sel)
        };
        let icon_sz = (size.x.min(size.y) * 0.56).clamp(14.0, 16.5);
        icons::paint(p, Rect::from_center_size(rect.center(), Vec2::splat(icon_sz)), icon, color);
        if badge && enabled {
            let dot = Pos2::new(rect.right() - 6.0, rect.top() + 6.0);
            p.circle_filled(dot, 3.0, *ACCENT);
        }
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, tip));
    resp.on_hover_text(tip)
}

/// Sleek compact ribbon tool button: crisp 15px vector icon +
/// short label + optional dropdown chevron, fixed height (`28px`), smooth hover
/// and selected accent tint, zero border clutter.
pub fn ribbon_btn(ui: &mut Ui, icon: Icon, label: &str, selected: bool, dropdown: bool, tip: &str) -> Response {
    let font = FontId::proportional(12.5);
    let galley = if label.is_empty() {
        None
    } else {
        Some(ui.painter().layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER))
    };
    let text_w = galley.as_ref().map_or(0.0, |g| g.size().x);
    let pad_l = 8.0;
    let pad_r = if dropdown { 6.0 } else { 9.0 };
    let icon_w = 15.0;
    let gap = if text_w > 0.0 { 6.0 } else { 0.0 };
    let chev_w = if dropdown { 11.0 } else { 0.0 };
    let w = pad_l + icon_w + gap + text_w + chev_w + pad_r;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
    let enabled = ui.is_enabled();
    let hot = enabled && (resp.hovered() || resp.has_focus());
    let pressed = enabled && resp.is_pointer_button_down_on();
    let hov = hover_t(ui, resp.id, hot);
    let sel = toggle_t(ui, resp.id, selected);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hc = theme::is_high_contrast();
        let fill = if !enabled {
            Color32::TRANSPARENT
        } else if pressed {
            if selected { mix(ACCENT_SOFT, ACCENT, 0.20) } else { *PRESSED }
        } else {
            mix(HOVER.gamma_multiply(hov), mix(ACCENT_SOFT, ACCENT, 0.08 * hov), sel)
        };
        let stroke = if hc && selected {
            Stroke::new(1.0, *ACCENT)
        } else if hc && (hot || pressed) {
            Stroke::new(1.0, *HOVER_EDGE)
        } else {
            Stroke::NONE
        };
        if fill.a() > 0 || stroke != Stroke::NONE {
            p.rect(rect, CornerRadius::same(RADIUS), fill, stroke, StrokeKind::Inside);
        }
        let icon_col = if !enabled {
            *TEXT_DISABLED
        } else {
            mix(mix(TEXT_DIM, TEXT_STRONG, hov), ACCENT, sel)
        };
        let text_col = if !enabled {
            *TEXT_DISABLED
        } else {
            mix(mix(TEXT, TEXT_STRONG, hov), ACCENT, sel)
        };
        let icon_rect = Rect::from_center_size(Pos2::new(rect.left() + pad_l + icon_w * 0.5, rect.center().y), Vec2::splat(icon_w));
        icons::paint(p, icon_rect, icon, icon_col);
        if let Some(g) = galley {
            let x = rect.left() + pad_l + icon_w + gap;
            let y = rect.center().y - g.size().y * 0.5;
            p.galley(Pos2::new(x, y), g, text_col);
        }
        if dropdown {
            let cx = rect.right() - pad_r - 3.5;
            let cy = rect.center().y + 0.5;
            let chev_col = if !enabled { *TEXT_DISABLED } else { mix(TEXT_DIM, text_col, hov.max(sel)) };
            p.line(
                vec![Pos2::new(cx - 2.6, cy - 1.3), Pos2::new(cx, cy + 1.5), Pos2::new(cx + 2.6, cy - 1.3)],
                Stroke::new(1.25, chev_col),
            );
        }
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, if tip.is_empty() { label } else { tip }));
    if tip.is_empty() { resp } else { resp.on_hover_text(tip) }
}

/// Primary vibrant CTA button (white text on royal cobalt fill, smooth hover).
pub fn primary_btn(ui: &mut Ui, label: &str, min_size: Vec2) -> Response {
    let font = theme::semibold(13.0);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    let size = Vec2::new((galley.size().x + 24.0).max(min_size.x), min_size.y.max(30.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    let hot = enabled && (resp.hovered() || resp.has_focus());
    let pressed = enabled && resp.is_pointer_button_down_on();
    let hov = hover_t(ui, resp.id, hot);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let fill = if !enabled {
            FIELD_EDGE.gamma_multiply(0.55)
        } else if pressed {
            mix(ACCENT_FILL, Color32::BLACK, 0.14)
        } else {
            mix(ACCENT_FILL, Color32::WHITE, 0.08 * hov)
        };
        p.rect_filled(rect, CornerRadius::same(RADIUS), fill);
        let tc = if enabled { *ON_ACCENT_FILL } else { *TEXT_DISABLED };
        p.galley(Pos2::new(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5), galley, tc);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    resp
}

/// Modern unified pill-track segmented control: recessed pill track with a
/// smooth elevated active pill inside. Returns `Some(new_val)` when changed.
pub fn segmented_pill<V: PartialEq + Copy>(ui: &mut Ui, id_salt: &str, current: V, options: &[(V, &str)]) -> Option<V> {
    let mut out = None;
    let frame = egui::Frame::new()
        .fill(*FIELD_BG)
        .stroke(Stroke::new(1.0, *CHROME_EDGE))
        .corner_radius(CornerRadius::same(RADIUS + 1))
        .inner_margin(egui::Margin::same(2));
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (idx, &(v, text)) in options.iter().enumerate() {
                let on = v == current;
                let font = if on { theme::semibold(12.5) } else { FontId::proportional(12.5) };
                let galley = ui.painter().layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
                let size = Vec2::new((galley.size().x + 18.0).max(46.0), 24.0);
                let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                let enabled = ui.is_enabled();
                let hot = enabled && (resp.hovered() || resp.has_focus());
                let hov = hover_t(ui, Id::unique((id_salt, idx)), hot);
                let sel = toggle_t(ui, Id::unique((id_salt, "sel", idx)), on);
                if ui.is_rect_visible(rect) {
                    let p = ui.painter();
                    let active_bg = if theme::is_high_contrast() {
                        *ACCENT_SOFT
                    } else if theme::is_light() {
                        *SURFACE_BG
                    } else {
                        mix(SURFACE_BG, HOVER, 0.65)
                    };
                    let fill = mix(HOVER.gamma_multiply(hov * 0.7), active_bg, sel);
                    let stroke = if sel > 0.05 {
                        Stroke::new(1.0, mix(Color32::TRANSPARENT, if theme::is_high_contrast() { *ACCENT } else { *FIELD_EDGE }, sel))
                    } else {
                        Stroke::NONE
                    };
                    if fill.a() > 0 || stroke != Stroke::NONE {
                        p.rect(rect, CornerRadius::same(RADIUS_SM), fill, stroke, StrokeKind::Inside);
                    }
                    let tc = if !enabled {
                        *TEXT_DISABLED
                    } else {
                        mix(mix(TEXT_DIM, TEXT, hov), if theme::is_high_contrast() { *ACCENT } else { *TEXT_STRONG }, sel)
                    };
                    p.galley(Pos2::new(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5), galley, tc);
                }
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, enabled, on, text));
                if resp.clicked() && !on {
                    out = Some(v);
                }
            }
        });
    });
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

/// Draw a sleek subtle drop-shadow card background (used on welcome tools & panels).
pub fn paint_card(p: &egui::Painter, rect: Rect, radius: u8, hover: f32, pressed: bool) {
    let fill = if pressed {
        *PRESSED
    } else {
        mix(CARD_BG, HOVER, hover * 0.72)
    };
    let edge = mix(CARD_EDGE, HOVER_EDGE, hover);
    p.rect(rect, CornerRadius::same(radius), fill, Stroke::new(1.0, edge), StrokeKind::Inside);
}

/// Vertical icon rail button (42px left strip) with smooth hover and a
/// crisp left accent pill indicator when active.
pub fn rail_btn(ui: &mut Ui, icon: Icon, active: bool, dimmed: bool, tip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(34.0, 34.0), Sense::click());
    let enabled = ui.is_enabled();
    let hot = enabled && (resp.hovered() || resp.has_focus());
    let hover = hover_t(ui, resp.id.with("rh"), hot);
    let act = toggle_t(ui, resp.id.with("ra"), active);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hc = crate::theme::is_high_contrast();
        let fill = if !enabled {
            Color32::TRANSPARENT
        } else if resp.is_pointer_button_down_on() {
            *PRESSED
        } else if act > 0.01 {
            mix(HOVER.gamma_multiply(hover), *ACCENT_SOFT, act)
        } else {
            HOVER.gamma_multiply(hover)
        };
        let stroke = if hc && active {
            Stroke::new(1.0, *ACCENT)
        } else if hc && hot {
            Stroke::new(1.0, *HOVER_EDGE)
        } else {
            Stroke::NONE
        };
        if fill.a() > 0 || stroke != Stroke::NONE {
            p.rect(rect, CornerRadius::same(RADIUS), fill, stroke, StrokeKind::Inside);
        }
        if act > 0.01 {
            let h = 16.0 * act;
            let bar = Rect::from_center_size(Pos2::new(rect.left() - 2.5, rect.center().y), Vec2::new(3.0, h));
            p.rect_filled(bar, CornerRadius::same(2), ACCENT.gamma_multiply(act));
        }
        let fg = if !enabled || (dimmed && !active) {
            mix(*TEXT_DISABLED, *TEXT_DIM, hover)
        } else {
            mix(mix(*TEXT_DIM, *TEXT_STRONG, hover), *ACCENT, act)
        };
        icons::paint(p, Rect::from_center_size(rect.center(), Vec2::splat(16.0)), icon, fg);
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, enabled, active, tip));
    resp.on_hover_text(tip)
}

/// Interactive smooth logarithmic zoom slider for the bottom status bar.
/// Returns `Some(new_zoom_rel)` while dragged/clicked, or `Some(1.0)` on double-click.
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

/// Compact pill chip showing a label and optional shortcut (e.g. Command Palette trigger in Header).
pub fn header_pill(ui: &mut Ui, icon: Icon, label: &str, shortcut: &str, tip: &str) -> Response {
    let label_g = ui.painter().layout_no_wrap(label.to_owned(), FontId::proportional(12.0), Color32::PLACEHOLDER);
    let keys_g = (!shortcut.is_empty()).then(|| ui.painter().layout_no_wrap(shortcut.to_owned(), FontId::proportional(10.5), Color32::PLACEHOLDER));
    let keys_w = keys_g.as_ref().map_or(0.0, |k| 8.0 + k.size().x + 10.0);
    let w = 10.0 + 14.0 + 6.0 + label_g.size().x + keys_w + 8.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
    let enabled = ui.is_enabled();
    let hot = enabled && (resp.hovered() || resp.has_focus());
    let hover = hover_t(ui, resp.id.with("hp"), hot);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let fill = if resp.is_pointer_button_down_on() {
            *PRESSED
        } else {
            mix(CARD_BG, HOVER, hover)
        };
        let edge = mix(FIELD_EDGE, HOVER_EDGE, hover);
        p.rect(rect, CornerRadius::same(RADIUS), fill, Stroke::new(1.0, edge), StrokeKind::Inside);
        let cy = rect.center().y;
        let icon_c = mix(TEXT_DIM, TEXT_STRONG, hover);
        icons::paint(p, Rect::from_center_size(Pos2::new(rect.left() + 17.0, cy), Vec2::splat(13.5)), icon, icon_c);
        p.galley(Pos2::new(rect.left() + 30.0, cy - label_g.size().y * 0.5), label_g, mix(TEXT_DIM, TEXT, hover));
        if let Some(kg) = keys_g {
            let kw = kg.size().x + 10.0;
            let kr = Rect::from_min_size(Pos2::new(rect.right() - 6.0 - kw, cy - 8.5), Vec2::new(kw, 17.0));
            p.rect(kr, CornerRadius::same(4), *CHROME_BG, Stroke::new(1.0, *CHROME_EDGE), StrokeKind::Inside);
            p.galley(Pos2::new(kr.left() + 5.0, cy - kg.size().y * 0.5), kg, *TEXT_DIM);
        }
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, tip));
    resp.on_hover_text(tip)
}
