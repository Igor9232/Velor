//! Where you are in the document and how you see it: pages, zoom, view.
//! The dock has a strip of its own, so that the last line of a fitted page
//! is never covered.
use super::{layout_items, menu_item, scroll_menu, select_all_on_focus, Ui, UiAction, UiInput, ZOOM_PRESETS};
use crate::{
    icons::Icon,
    l10n::{common::T, Text},
    motion,
    theme::{self, POPUP_BG, POPUP_EDGE, TEXT_DIM},
    viewport::{Fit, Viewport},
};
use egui::{vec2, Align, Align2, FontId, Id, Key, Layout, Margin, Popup, Rect, Stroke, StrokeKind, TextEdit, UiBuilder, Vec2};

const HIT: Vec2 = Vec2::splat(32.);
/// A divider with the air on both sides of it.
const RULE: f32 = 13.;

impl Ui {
    pub(super) fn dock(&mut self, ui: &mut egui::Ui, inp: &UiInput, vp: &mut Viewport, actions: &mut Vec<UiAction>) {
        let max = ui.max_rect();
        let width = max.width();
        let n = vp.page_count();
        let cur = vp.current_page().map_or(0, |p| p + 1);
        let labels = inp.extras.labels().is_some() && width > 440.;

        let labelled = labels && cur > 0 && inp.extras.labels().is_some_and(|l| l.differs_from_number(cur - 1));
        self.count_text = if labelled { format!("({cur} / {n})") } else { format!("/ {n}") };
        let count = ui.painter().layout_no_wrap(self.count_text.clone(), FontId::proportional(theme::BODY), *TEXT_DIM);
        // The field is as wide as the longest number it can hold.
        let field_w = if labels { 48. } else { 16. + 8.5 * n.max(10).to_string().len() as f32 };
        let count_w = count.size().x + 12.;
        let view = T::MenuView.get();
        let view_w = ui.painter().layout_no_wrap(view.into(), FontId::proportional(theme::BODY), *TEXT_DIM).size().x + 60.;

        // What is always there, then what fits, the most useful first.
        let mut total = 2. * HIT.x + field_w + 6. + count_w + RULE + 62. + 16.;
        let mut fits = |w: f32| {
            let ok = total + w <= width - 12.;
            if ok {
                total += w;
            }
            ok
        };
        let step = fits(2. * HIT.x);
        let view_menu = fits(RULE + 50.);
        let view_label = view_menu && fits(view_w - 50.);
        let fit = fits(2. * HIT.x);
        let pointers = fits(2. * HIT.x + RULE);

        let enter = motion::entrance(ui, Id::unique("dock-enter"), 0.3);
        let dock = Rect::from_center_size(max.center() + vec2(0., 10. * (1. - enter) - 3.), vec2(total.min(width - 6.), 42.));
        let p = ui.painter();
        if !theme::is_high_contrast() {
            let shade = theme::SHADOW.gamma_multiply(0.8 * enter);
            p.add(egui::epaint::Shadow { offset: [0, 3], blur: 14, spread: 0, color: shade }.as_shape(dock, theme::RADIUS_LG));
        }
        p.rect_filled(dock, theme::RADIUS_LG, *POPUP_BG);
        if !theme::is_light() || theme::is_high_contrast() {
            p.rect_stroke(dock, theme::RADIUS_LG, Stroke::new(1., *POPUP_EDGE), StrokeKind::Inside);
        }
        let inner = dock.shrink2(vec2(8., 5.));
        ui.scope_builder(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 0.;
            ui.multiply_opacity(enter);
            if pointers {
                for (hand, icon, tip) in [(false, Icon::SelectCursor, T::MenuSelectTool), (true, Icon::Hand, T::MenuHandTool)] {
                    if motion::icon_btn(ui, icon, HIT, inp.hand == hand, tip.get()).clicked() && inp.hand != hand {
                        actions.push(UiAction::SetHand(hand));
                    }
                }
                motion::v_divider(ui, 16., 6.);
            }
            ui.add_enabled_ui(cur > 1, |ui| {
                if motion::icon_btn(ui, Icon::Left, HIT, false, T::TipPrevPage.get()).clicked() {
                    vp.prev_page();
                }
            });
            self.page_field(ui, inp, vp, cur, n, field_w);
            let (r, _) = ui.allocate_exact_size(vec2(count_w, 30.), egui::Sense::hover());
            ui.painter().galley(r.left_center() + vec2(6., -count.size().y * 0.5), count, *TEXT_DIM);
            ui.add_enabled_ui(cur < n, |ui| {
                if motion::icon_btn(ui, Icon::Right, HIT, false, T::TipNextPage.get()).clicked() {
                    vp.next_page();
                }
            });
            motion::v_divider(ui, 16., 6.);
            if step && motion::icon_btn(ui, Icon::Minus, HIT, false, T::TipZoomOut.get()).clicked() {
                vp.zoom_by_centre(0.8, inp.now);
            }
            self.zoom_button(ui, inp, vp, !view_menu, actions);
            if step && motion::icon_btn(ui, Icon::Plus, HIT, false, T::TipZoomIn.get()).clicked() {
                vp.zoom_by_centre(1.25, inp.now);
            }
            if fit {
                if motion::icon_btn(ui, Icon::FitWidth, HIT, vp.fit() == Some(Fit::Width), T::TipFitWidth.get()).clicked() {
                    vp.fit_width(inp.now);
                }
                if motion::icon_btn(ui, Icon::FitPage, HIT, vp.fit() == Some(Fit::Page), T::TipFitPage.get()).clicked() {
                    vp.fit_page(inp.now);
                }
            }
            if view_menu {
                motion::v_divider(ui, 16., 6.);
                let label = if view_label { view } else { "" };
                let button = motion::ribbon_btn(ui, Icon::Eye, label, false, true, T::ViewTools.get());
                let id = Id::unique("reading-options");
                scroll_menu(Popup::menu(&button).id(id).align(egui::RectAlign::TOP_END), |ui| {
                    layout_items(ui, inp.page_mode, inp.paged, actions);
                    ui.separator();
                    for (label, keys, page) in [(T::MenuFirstPage, "Home", 0), (T::MenuLastPage, "End", n.saturating_sub(1))] {
                        if menu_item(ui, label.get(), keys, false) {
                            vp.go_to_page(page);
                        }
                    }
                    ui.separator();
                    super::header::read_menu(ui, inp, actions);
                });
                if super::take_keep_menu_open(ui.ctx()) {
                    Popup::open_id(ui.ctx(), id);
                }
            }
        });
    }

    fn page_field(&mut self, ui: &mut egui::Ui, inp: &UiInput, vp: &mut Viewport, cur: usize, n: usize, width: f32) {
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
        let r = ui
            .add(
                TextEdit::singleline(&mut self.page_text)
                    .id(id)
                    .desired_width(width)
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
    }

    /// The zoom level; a click lists the others. `layouts`: the page layouts
    /// too, when there is no room for the view menu.
    fn zoom_button(&mut self, ui: &mut egui::Ui, inp: &UiInput, vp: &mut Viewport, layouts: bool, actions: &mut Vec<UiAction>) {
        let zoom = vp.zoom_relative();
        if self.zoom_text_for != Some(zoom.to_bits()) {
            self.zoom_text.clear();
            crate::l10n::write_percent(&mut self.zoom_text, zoom * 100.);
            self.zoom_text_for = Some(zoom.to_bits());
        }
        let (r, zresp) = ui.allocate_exact_size(vec2(62., 32.), egui::Sense::click());
        let f = motion::feedback(ui, &zresp, r, false);
        ui.painter().text(r.center(), Align2::CENTER_CENTER, &self.zoom_text, theme::semibold(theme::BODY), f.ink);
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
            if layouts {
                ui.separator();
                layout_items(ui, inp.page_mode, inp.paged, actions);
            }
        });
    }
}
