//! The strip of document tabs under the toolbar (egui side; the documents
//! themselves are in `app/tabs.rs`).
//!
//! It is shown only while two or more documents are open: with one document
//! nothing here runs. The strip is plain data ([`Strip`]) rebuilt only when
//! the tabs change, and its [`Strip::generation`] is the only thing it adds to
//! the interface cache key, so scrolling never makes egui run because of it.

use std::path::{Path, PathBuf};

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Color32, CornerRadius, FontId, Frame, Id, Margin, Rect, Sense, Stroke, Vec2};

use crate::icons::{self, Icon};
use crate::l10n::Text;
use text::T;
use crate::motion;
use crate::theme::{ACCENT, CHROME_BG, CHROME_EDGE, HOVER, HOVER_EDGE, PRESSED, RADIUS_SM, SURFACE_BG, TEXT, TEXT_DIM, TEXT_STRONG};
use crate::ui::UiAction;

/// Height of the strip, points.
pub const STRIP_H: f32 = 32.0;
/// A tab never gets narrower than this (more tabs scroll) or wider than
/// `MAX_W`.
const MIN_W: f32 = 120.0;
const MAX_W: f32 = 236.0;

/// All user-visible text of the tab strip, in English and Croatian.
pub mod text {
    use crate::l10n::texts;

    texts! { pub enum T {
        Close = "Close", "Zatvori";
        CloseOthers = "Close others", "Zatvori ostale";
        CloseRight = "Close to the right", "Zatvori desno";
        ShowInFolder = "Show in folder", "Prikaži u mapi";
        CopyPath = "Copy path", "Kopiraj putanju";
        CloseTip = "Close  (Ctrl+W)", "Zatvori  (Ctrl+W)";
        MenuClose = "Close document", "Zatvori dokument";
    } }

    pub const SHORTCUT_CLOSE: &str = "Ctrl+W";

    #[cfg(test)]
    pub fn check_texts() {
        crate::l10n::tests::check_table::<T>();
    }
}

/// One tab as the strip shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct TabView {
    /// Stable for the life of the tab (egui ids, dragging).
    pub id: u64,
    pub name: String,
    pub path: Option<PathBuf>,
    /// Unsaved changes ("•" before the name).
    pub dirty: bool,
}

/// The tabs in strip order and which one is shown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Strip {
    pub tabs: Vec<TabView>,
    pub active: usize,
    /// Bumped whenever anything the strip shows changes.
    pub generation: u64,
}

/// What the user did with the strip (indices in strip order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabAction {
    Select(usize),
    Close(usize),
    CloseOthers(usize),
    CloseRight(usize),
    ShowInFolder(usize),
    CopyPath(usize),
    /// Dragged from one place to another.
    Move { from: usize, to: usize },
    /// The shown tab (the main menu's "Close document").
    CloseShown,
}

/// The main menu's entry for closing the shown document.
pub fn menu_items(ui: &mut egui::Ui, enabled: bool, actions: &mut Vec<UiAction>) {
    if item(ui, T::MenuClose.get(), text::SHORTCUT_CLOSE, enabled) {
        actions.push(UiAction::Tab(TabAction::CloseShown));
    }
}

/// Width of each tab for `n` tabs in `avail` points.
pub fn tab_width(n: usize, avail: f32) -> f32 {
    if n == 0 {
        return MAX_W;
    }
    (avail / n as f32).clamp(MIN_W, MAX_W)
}

/// Where a tab dragged with its centre at `x` (points from the left of the
/// first tab) lands, for `n` tabs of width `w`.
pub fn drop_index(x: f32, w: f32, n: usize) -> usize {
    if n == 0 || w <= 0.0 {
        return 0;
    }
    ((x / w).floor().max(0.0) as usize).min(n - 1)
}

/// Draw the strip (a top panel: call it right after the ribbon).
pub fn show(ui: &mut egui::Ui, strip: &Strip, actions: &mut Vec<UiAction>) {
    let r = egui::Panel::top("tab-strip")
        .exact_size(STRIP_H)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::new().fill(*CHROME_BG).inner_margin(Margin { left: 8, right: 8, top: 4, bottom: 0 }))
        .show(ui, |ui| tabs(ui, strip, actions));
    let b = r.response.rect;
    ui.painter().line_segment([b.left_bottom(), b.right_bottom()], Stroke::new(1.0, *CHROME_EDGE));
}

#[derive(Clone, Copy)]
struct TabDrag {
    tab_id: u64,
    start_x: f32,
    grab_x: f32,
    cur_x: f32,
    active: bool,
}

fn tabs(ui: &mut egui::Ui, strip: &Strip, actions: &mut Vec<UiAction>) {
    let n = strip.tabs.len();
    let new_btn_w = 30.0;
    let avail = (ui.available_width() - new_btn_w - 4.0).max(MIN_W);
    let w = tab_width(n, avail);
    let h = ui.available_height();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let scroll_w = (n as f32 * w).min(avail);
        ui.allocate_ui(Vec2::new(scroll_w, h), |ui| {
            let mut push = |a: TabAction| actions.push(UiAction::Tab(a));
            egui::ScrollArea::horizontal()
                .id_salt("tab-strip-scroll")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.horizontal(|ui| {
                        let left = ui.cursor().min.x;
                        let top = ui.cursor().min.y;
                        let max_rel = ((n.saturating_sub(1)) as f32 * w).max(0.0);
                        let drag_key = Id::unique("tab-strip-drag");
                        let mut drag_state = ui.data(|d| d.get_temp::<TabDrag>(drag_key));
                        // Drop stale drag state if the dragged tab was closed or pointer released outside.
                        if let Some(ds) = drag_state {
                            if !strip.tabs.iter().any(|t| t.id == ds.tab_id) || !ui.input(|i| i.pointer.primary_down()) {
                                drag_state = None;
                            }
                        }

                        // Pass 1: allocate deterministic hit slots and update drag / click / context menu state.
                        struct Slot {
                            idx: usize,
                            rect: Rect,
                            resp: egui::Response,
                            close: egui::Response,
                            over: bool,
                            hover_t: f32,
                            active: bool,
                            show_close: bool,
                            close_alpha: f32,
                        }
                        let mut slots = Vec::with_capacity(n);
                        let mut active_drag: Option<(usize, f32, usize)> = None;

                        for (i, t) in strip.tabs.iter().enumerate() {
                            let active = i == strip.active;
                            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click_and_drag());
                            crate::a11y::tab(&resp, &t.name, t.dirty, active);
                            let seen = Id::unique("tab-strip-seen");
                            if active && ui.data(|d| d.get_temp::<u64>(seen)) != Some(strip.generation) {
                                if ui.clip_rect().expand(1.0).contains_rect(rect) {
                                    ui.data_mut(|d| d.insert_temp(seen, strip.generation));
                                } else {
                                    resp.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
                                    ui.ctx().request_repaint();
                                }
                            }
                            if resp.drag_started_by(egui::PointerButton::Primary) {
                                if let Some(p) = ui.ctx().pointer_interact_pos() {
                                    drag_state = Some(TabDrag {
                                        tab_id: t.id,
                                        start_x: p.x,
                                        grab_x: (p.x - rect.left()).clamp(0.0, w),
                                        cur_x: p.x,
                                        active: false,
                                    });
                                }
                            }
                            if resp.dragged_by(egui::PointerButton::Primary) {
                                if let (Some(ds), Some(p)) = (drag_state.as_mut().filter(|d| d.tab_id == t.id), ui.ctx().pointer_interact_pos()) {
                                    ds.cur_x = p.x;
                                    if !ds.active && (p.x - ds.start_x).abs() > 4.0 {
                                        ds.active = true;
                                        if !active {
                                            push(TabAction::Select(i));
                                        }
                                    }
                                    if ds.active {
                                        let rel = (p.x - ds.grab_x - left).clamp(0.0, max_rel);
                                        let to = drop_index(rel + w * 0.5, w, n);
                                        active_drag = Some((i, rel, to));
                                    }
                                }
                            }
                            if resp.drag_stopped() {
                                if let Some(ds) = drag_state.filter(|d| d.tab_id == t.id) {
                                    if ds.active {
                                        let px = ui.ctx().pointer_interact_pos().map_or(ds.cur_x, |p| p.x);
                                        let rel = (px - ds.grab_x - left).clamp(0.0, max_rel);
                                        let to = drop_index(rel + w * 0.5, w, n);
                                        // Seed animation position from the exact drop offset so it glides smoothly into its slot.
                                        ui.ctx().animate_value_with_time(Id::unique(("tab-x", t.id)), rel, 0.0);
                                        if to != i {
                                            push(TabAction::Move { from: i, to });
                                        }
                                        ui.ctx().request_repaint();
                                    }
                                    drag_state = None;
                                }
                            }
                            let dragging_any = active_drag.is_some();
                            let over = !dragging_any && resp.contains_pointer();
                            let hover_t = motion::hover_t(ui, Id::unique(("tab-hover", t.id)), over);
                            let close_rect = Rect::from_center_size(egui::pos2(rect.right() - 14.0, rect.center().y), Vec2::splat(18.0));
                            let close = ui.interact(close_rect, Id::unique(("tab-close", t.id)), Sense::click());
                            crate::a11y::label(&close, egui::accesskit::Role::Button, T::CloseTip.get());
                            let show_close = active || hover_t > 0.02 || close.has_focus();
                            let close_alpha = if active || close.has_focus() { 1.0 } else { hover_t };

                            if !dragging_any && close.clicked() {
                                push(TabAction::Close(i));
                            } else if !dragging_any && resp.middle_clicked() {
                                push(TabAction::Close(i));
                            } else if !dragging_any && resp.clicked() && !active {
                                push(TabAction::Select(i));
                            }
                            let close_over = !dragging_any && close.contains_pointer();
                            if show_close && !dragging_any {
                                close.clone().on_hover_text(T::CloseTip.get());
                            }
                            let path = t.path.clone();
                            resp.context_menu(|ui| {
                                crate::ui::menu_style(ui.style_mut());
                                ui.set_min_width(204.0);
                                if item(ui, T::Close.get(), text::SHORTCUT_CLOSE, true) {
                                    push(TabAction::Close(i));
                                }
                                if item(ui, T::CloseOthers.get(), "", n > 1) {
                                    push(TabAction::CloseOthers(i));
                                }
                                if item(ui, T::CloseRight.get(), "", i + 1 < n) {
                                    push(TabAction::CloseRight(i));
                                }
                                ui.separator();
                                if item(ui, T::ShowInFolder.get(), "", path.is_some()) {
                                    push(TabAction::ShowInFolder(i));
                                }
                                if item(ui, T::CopyPath.get(), "", path.is_some()) {
                                    push(TabAction::CopyPath(i));
                                }
                            });
                            if let Some(p) = &t.path {
                                if over && !close_over && !dragging_any {
                                    resp.clone().on_hover_text(p.display().to_string());
                                }
                            }
                            slots.push(Slot { idx: i, rect, resp, close, over, hover_t, active, show_close, close_alpha });
                        }

                        // Persist updated drag state for the next frame.
                        ui.data_mut(|d| match drag_state {
                            Some(ds) => {
                                d.insert_temp(drag_key, ds);
                            }
                            None => d.remove::<TabDrag>(drag_key),
                        });
                        if active_drag.is_some() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        }

                        // Pass 2: paint every non-dragged tab smoothly slid to its live slot.
                        for s in &slots {
                            let t = &strip.tabs[s.idx];
                            if active_drag.is_some_and(|(from, _, _)| from == s.idx) {
                                continue;
                            }
                            let visual_slot = match active_drag {
                                Some((from, _, to)) => {
                                    if from < to && s.idx > from && s.idx <= to {
                                        s.idx - 1
                                    } else if from > to && s.idx >= to && s.idx < from {
                                        s.idx + 1
                                    } else {
                                        s.idx
                                    }
                                }
                                None => s.idx,
                            };
                            let target_rel = visual_slot as f32 * w;
                            let anim_rel = motion::anim_f32(ui, Id::unique(("tab-x", t.id)), target_rel, 0.14);
                            let draw_rect = Rect::from_min_size(egui::pos2(left + anim_rel, top), Vec2::new(w, h));
                            if ui.is_rect_visible(draw_rect) {
                                let shift = draw_rect.left() - s.rect.left();
                                let close_r = s.close.rect.translate(Vec2::new(shift, 0.0));
                                let _ = s.over;
                                paint_tab(
                                    ui,
                                    draw_rect,
                                    t,
                                    s.active,
                                    s.hover_t,
                                    close_r,
                                    s.close.id,
                                    s.close.hovered() && active_drag.is_none(),
                                    s.close.is_pointer_button_down_on() && active_drag.is_none(),
                                    s.show_close,
                                    s.close_alpha,
                                    s.resp.is_pointer_button_down_on() && active_drag.is_none(),
                                    false,
                                );
                            }
                        }

                        // Pass 3: paint the actively dragged tab LAST on top, smoothly following the cursor.
                        if let Some((from, rel, _)) = active_drag {
                            let s = &slots[from];
                            let t = &strip.tabs[from];
                            ui.ctx().animate_value_with_time(Id::unique(("tab-x", t.id)), rel, 0.0);
                            let draw_rect = Rect::from_min_size(egui::pos2(left + rel, top), Vec2::new(w, h));
                            let close_r = Rect::from_center_size(egui::pos2(draw_rect.right() - 14.0, draw_rect.center().y), Vec2::splat(18.0));
                            paint_tab(ui, draw_rect, t, true, 1.0, close_r, s.close.id, false, false, true, 1.0, false, true);
                        }
                    });
                });
        });
        // Open another PDF button (`+`) right beside the tabs.
        if motion::icon_btn(ui, Icon::Plus, Vec2::new(26.0, 24.0), false, crate::l10n::common::T::TipNewTab.get()).clicked() {
            actions.push(UiAction::OpenDialog);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_tab(
    ui: &egui::Ui,
    rect: Rect,
    t: &TabView,
    active: bool,
    hover_t: f32,
    close_rect: Rect,
    close_id: Id,
    close_hovered: bool,
    close_down: bool,
    show_close: bool,
    close_alpha: f32,
    pressed: bool,
    lifted: bool,
) {
    let body = rect.shrink2(Vec2::new(1.5, 0.0));
    let hc = crate::theme::is_high_contrast();
    let fill = if active || lifted {
        *SURFACE_BG
    } else if pressed {
        *PRESSED
    } else if hover_t > 0.01 {
        motion::mix(Color32::TRANSPARENT, *HOVER, hover_t)
    } else {
        Color32::TRANSPARENT
    };
    let p = ui.painter();
    let cr = CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 };
    if lifted && !hc {
        // Subtle elevation shadow under the floating dragged tab.
        let alpha = if crate::theme::is_light() { 26 } else { 85 };
        p.rect_filled(body.expand2(Vec2::new(2.0, 0.0)).translate(Vec2::new(0.0, 1.0)), cr, Color32::from_black_alpha(alpha));
    }
    if fill.a() > 0 {
        p.rect_filled(body, cr, fill);
    }
    if active || lifted {
        // Crisp top-and-sides hairline border + modern accent top pill.
        let edge = if hc || lifted { *ACCENT } else { *CHROME_EDGE };
        p.line_segment([body.left_bottom(), body.left_top() + Vec2::new(0.0, 5.0)], Stroke::new(1.0, edge));
        p.line_segment([body.right_bottom(), body.right_top() + Vec2::new(0.0, 5.0)], Stroke::new(1.0, edge));
        p.rect_filled(
            Rect::from_min_max(
                egui::pos2(body.left() + 8.0, body.top()),
                egui::pos2(body.right() - 8.0, body.top() + 2.0),
            ),
            CornerRadius::same(1),
            *ACCENT,
        );
    } else {
        if hc && hover_t > 0.5 {
            p.rect_stroke(body, cr, Stroke::new(1.0, *HOVER_EDGE), egui::StrokeKind::Inside);
        }
        if hover_t < 0.2 {
            // Subtle hairline between neighbouring idle tabs.
            p.line_segment(
                [rect.right_top() + Vec2::new(0.0, 7.0), rect.right_bottom() - Vec2::new(0.0, 7.0)],
                Stroke::new(1.0, CHROME_EDGE.gamma_multiply(1.0 - hover_t)),
            );
        }
    }
    // Fixed text bounds (always reserving the close button slot) -> ZERO jump on hover!
    let text_left = rect.left() + 12.0;
    let text_right = rect.right() - 27.0;
    let max_w = (text_right - text_left).max(8.0);
    let color = if active || lifted { *TEXT_STRONG } else { motion::mix(*TEXT_DIM, *TEXT, hover_t) };
    let mut job = LayoutJob::default();
    if t.dirty {
        job.append("• ", 0.0, TextFormat { font_id: crate::theme::semibold(13.0), color: *ACCENT, ..Default::default() });
    }
    let font = if active || lifted { crate::theme::semibold(12.5) } else { FontId::proportional(12.5) };
    job.append(&t.name, 0.0, TextFormat { font_id: font, color, ..Default::default() });
    job.wrap = TextWrapping::truncate_at_width(max_w);
    let galley = p.layout_job(job);
    let y = rect.center().y - galley.size().y * 0.5;
    p.galley(egui::pos2(text_left, y), galley, color);
    if show_close {
        let r = close_rect;
        let ch = motion::hover_t(ui, close_id.with("ch"), close_hovered);
        if close_down {
            p.rect_filled(r, CornerRadius::same(RADIUS_SM), *PRESSED);
        } else if ch > 0.01 {
            p.rect_filled(r, CornerRadius::same(RADIUS_SM), HOVER.gamma_multiply(ch));
        }
        let c = motion::mix(*TEXT_DIM, *TEXT_STRONG, ch).gamma_multiply(close_alpha);
        icons::paint(p, Rect::from_center_size(r.center(), Vec2::splat(11.0)), Icon::Close, c);
    }
}

/// A context menu entry; closes the menu when chosen.
fn item(ui: &mut egui::Ui, label: &str, shortcut: &str, enabled: bool) -> bool {
    ui.add_enabled_ui(enabled, |ui| crate::ui::menu_item(ui, label, shortcut, false)).inner
}

/// Show `path` selected in Explorer.
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_shrink_to_a_minimum_and_drops_land_in_slots() {
        assert_eq!(tab_width(2, 1000.0), MAX_W);
        assert_eq!(tab_width(8, 1000.0), 125.0);
        assert_eq!(tab_width(40, 1000.0), MIN_W, "then the strip scrolls");
        assert_eq!(drop_index(-30.0, 100.0, 4), 0);
        assert_eq!(drop_index(150.0, 100.0, 4), 1);
        assert_eq!(drop_index(399.0, 100.0, 4), 3);
        assert_eq!(drop_index(5000.0, 100.0, 4), 3);
    }
}
