//! Center the navigation controls under the actual page area. Reserve their
//! own strip so that the last line of a fitted page is never covered.
use super::{layout_items, menu_item, scroll_menu, select_all_on_focus, PageMode, Ui, UiAction, UiInput, ZOOM_PRESETS};
use crate::{
    icons::Icon,
    l10n::{common::T, Text},
    motion,
    theme::{self, CHROME_BG, CHROME_EDGE, TEXT_DIM},
    viewport::{Fit, Viewport},
};
use egui::{vec2, Align, Align2, Id, Key, Layout, Margin, Popup, Rect, Stroke, StrokeKind, TextEdit, UiBuilder, Vec2};

const HIT: Vec2 = Vec2::splat(32.);
impl Ui {
    pub(super) fn dock(&mut self, ui: &mut egui::Ui, inp: &UiInput, vp: &mut Viewport, actions: &mut Vec<UiAction>) {
        let max = ui.max_rect();
        let width = max.width();
        let labels = inp.extras.labels().is_some() && width > 440.;
        let space = width - if labels { 46. } else { 0. };
        let ends = space > 780.;
        let pointers = space > 545.;
        let fit = space > 630.;
        let layout = space > 398.;
        let paper = space > 735.;
        let slider = space > 890.;
        let step = space > 325.;
        let total: f32 = 238.
            + if labels { 46. } else { 0. }
            + if ends { 64. } else { 0. }
            + if pointers { 110. } else { 0. }
            + if fit { 66. } else { 0. }
            + if layout { 62. } else { 0. }
            + if paper { 32. } else { 0. }
            + if slider { 80. } else { 0. }
            + if step { 64. } else { 0. };
        let enter = motion::entrance(ui, Id::unique("dock-enter"), 0.26);
        let dock = Rect::from_center_size(max.center() + vec2(0., 8. * (1. - enter) - 2.), vec2(total.min(width - 6.), 44.));
        let p = ui.painter();
        if !theme::is_high_contrast() {
            p.add(
                egui::epaint::Shadow { offset: [0, 2], blur: 9, spread: 0, color: theme::SHADOW.gamma_multiply(0.42 * enter) }
                    .as_shape(dock, 16),
            );
        }
        p.rect(dock, 16, *CHROME_BG, Stroke::new(1., *CHROME_EDGE), StrokeKind::Inside);
        let inner = dock.shrink2(vec2(8., 4.));
        ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 0.;
            ui.multiply_opacity(enter);
            if pointers {
                for (hand, icon, tip) in [(false, Icon::SelectCursor, T::MenuSelectTool), (true, Icon::Hand, T::MenuHandTool)] {
                    if motion::icon_btn(ui, icon, HIT, inp.hand == hand, tip.get()).clicked() && inp.hand != hand {
                        actions.push(UiAction::SetHand(hand));
                    }
                }
                if motion::icon_btn(ui, Icon::Rotate, HIT, false, T::TipRotate.get()).clicked() {
                    actions.push(UiAction::Rotate(true));
                }
                motion::v_divider(ui, 18., 6.);
            }
            let n = vp.page_count();
            let cur = vp.current_page().map_or(0, |p| p + 1);
            ui.add_enabled_ui(cur > 1, |ui| {
                if ends && motion::icon_btn(ui, Icon::FirstPage, HIT, false, T::TipFirstPage.get()).clicked() {
                    vp.go_to_page(0);
                }
                if motion::icon_btn(ui, Icon::Left, HIT, false, T::TipPrevPage.get()).clicked() {
                    vp.prev_page();
                }
            });
            let id = Id::unique("page_field");
            let shown = Some(cur);
            if std::mem::take(&mut self.focus_page) {
                ui.ctx().memory_mut(|m| m.request_focus(id));
            }
            if ui.ctx().memory(|m| m.has_focus(id)) {
                self.page_text_for = None;
            } else {
                let want = shown.filter(|&c| c >= 1).map(|c| inp.extras.page_label(c - 1));
                if self.page_text_for != Some(shown) || want.as_deref().unwrap_or("") != self.page_text {
                    self.page_text.clear();
                    if let Some(w) = want {
                        self.page_text.push_str(&w);
                    }
                    self.page_text_for = Some(shown);
                }
            }
            let field_w = if labels { 44. } else { 30. };
            let r = ui
                .add(
                    TextEdit::singleline(&mut self.page_text)
                        .id(id)
                        .desired_width(field_w)
                        .margin(Margin::symmetric(3, 4))
                        .align(Align2::CENTER_CENTER),
                )
                .on_hover_text(T::TipPage.get());
            crate::a11y::label(&r, egui::accesskit::Role::TextInput, T::TipPage.get());
            select_all_on_focus(ui, &r, id, &self.page_text);
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let typed = self.page_text.trim();
                let page =
                    inp.extras.find_page(typed, n).or_else(|| typed.parse::<usize>().ok().filter(|&p| p >= 1).map(|p| p.min(n.max(1)) - 1));
                if let Some(p) = page {
                    vp.go_to_page(p);
                }
                self.page_text_for = None;
            }

            let labelled = labels && cur > 0 && inp.extras.labels().is_some_and(|l| l.differs_from_number(cur - 1));
            self.count_text = if labelled { format!("({cur} / {n})") } else { format!("/ {n}") };
            let (r, _) = ui.allocate_exact_size(vec2(if labels { 76. } else { 44. }, 30.), egui::Sense::hover());
            ui.painter().text(r.left_center() + vec2(6., 0.), Align2::LEFT_CENTER, &self.count_text, theme::semibold(12.5), *TEXT_DIM);
            ui.add_enabled_ui(cur < n, |ui| {
                if motion::icon_btn(ui, Icon::Right, HIT, false, T::TipNextPage.get()).clicked() {
                    vp.next_page();
                }
                if ends && motion::icon_btn(ui, Icon::LastPage, HIT, false, T::TipLastPage.get()).clicked() {
                    vp.go_to_page(n.saturating_sub(1));
                }
            });
            motion::v_divider(ui, 18., 6.);
            if step && motion::icon_btn(ui, Icon::Minus, HIT, false, T::TipZoomOut.get()).clicked() {
                vp.zoom_by_centre(0.8, inp.now);
            }
            let zoom = vp.zoom_relative();
            if slider {
                if let Some(z) = motion::zoom_slider(ui, zoom, 80., T::TipZoomSlider.get()) {
                    vp.set_zoom_relative(z, false, inp.now);
                }
            }
            if step && motion::icon_btn(ui, Icon::Plus, HIT, false, T::TipZoomIn.get()).clicked() {
                vp.zoom_by_centre(1.25, inp.now);
            }
            if self.zoom_text_for != Some(zoom.to_bits()) {
                self.zoom_text.clear();
                crate::l10n::write_percent(&mut self.zoom_text, zoom * 100.);
                self.zoom_text_for = Some(zoom.to_bits());
            }
            let (r, zresp) = ui.allocate_exact_size(vec2(71., 32.), egui::Sense::click());
            let f = motion::feedback(ui, &zresp, r, false);
            ui.painter().text(r.center() - vec2(6., 0.), Align2::CENTER_CENTER, &self.zoom_text, theme::semibold(13.), f.ink);
            crate::icons::paint(ui.painter(), Rect::from_center_size(r.right_center() - vec2(11., 0.), Vec2::splat(13.)), Icon::Caret, f.ink);
            zresp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::TipZoomLevels.get()));
            let zresp = zresp.on_hover_text(T::TipZoomLevels.get()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let id = Id::unique("zoom-options");
            if self.open_menu == Some("zoom") {
                self.open_menu = None;
                Popup::open_id(ui.ctx(), id);
            }
            scroll_menu(Popup::menu(&zresp).id(id).align(egui::RectAlign::TOP_END), |ui| {
                ui.set_min_width(196.0);
                if menu_item(ui, T::FitWidth.get(), "Ctrl+2", vp.fit() == Some(Fit::Width)) {
                    vp.fit_width(inp.now);
                }
                if menu_item(ui, T::FitPage.get(), "Ctrl+0", vp.fit() == Some(Fit::Page)) {
                    vp.fit_page(inp.now);
                }
                if menu_item(ui, T::FitVisible.get(), "Ctrl+3", vp.fits_visible()) {
                    actions.push(UiAction::FitVisible);
                }
                if menu_item(ui, T::FitHeight.get(), "", vp.fits_height()) {
                    vp.fit_height(inp.now);
                }
                if menu_item(ui, T::ActualSize.get(), "Ctrl+1", false) {
                    vp.set_zoom_relative(1.0, true, inp.now);
                }
                crate::workflow::zoom_menu_item(ui, actions);
                ui.separator();
                for p in ZOOM_PRESETS {
                    if menu_item(ui, &crate::l10n::percent(p as f64), "", false) {
                        vp.set_zoom_relative(p as f64 / 100.0, true, inp.now);
                    }
                }

                if !layout {
                    ui.separator();
                    layout_items(ui, inp.page_mode, inp.paged, actions);
                }
            });
            if layout {
                motion::v_divider(ui, 18., 6.);
                if fit {
                    if motion::icon_btn(ui, Icon::FitWidth, HIT, vp.fit() == Some(Fit::Width), T::TipFitWidth.get()).clicked() {
                        vp.fit_width(inp.now);
                    }
                    if motion::icon_btn(ui, Icon::FitPage, HIT, vp.fit() == Some(Fit::Page), T::TipFitPage.get()).clicked() {
                        vp.fit_page(inp.now);
                    }
                }
                if paper {
                    let rm = crate::settings::get().reading;
                    use crate::readmode::Paper;
                    let icon = match rm.paper {
                        Paper::Day => Icon::Sun,
                        Paper::Night => Icon::Moon,
                        _ => Icon::BookOpen,
                    };
                    if motion::icon_btn(ui, icon, HIT, rm.paper != Paper::Day, T::TipCycleReading.get()).clicked() {
                        actions.push(UiAction::Settings(crate::settings::Change::Reading(rm.cycled())));
                    }
                }
                let mode = match inp.page_mode {
                    PageMode::Single => Icon::SinglePage,
                    PageMode::Two => Icon::TwoPages,
                    PageMode::TwoCover => Icon::TwoCover,
                };
                let layout = motion::ribbon_btn(ui, mode, "", inp.paged, true, T::TipLayout.get());
                scroll_menu(Popup::menu(&layout).align(egui::RectAlign::TOP_END), |ui| {
                    ui.set_min_width(236.);
                    layout_items(ui, inp.page_mode, inp.paged, actions);
                });
            }
        });
    }
}
