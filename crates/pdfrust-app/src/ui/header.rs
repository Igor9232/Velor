//! A document title bar and a separate, vertical workspace selector.
use super::{menu_item, request_menu_section, show_menu, take_keep_menu_open, DocStatus, RibbonTab, Ui, UiAction, UiInput};
use crate::edit::{EditAction, UiState};
use crate::icons::{self, Icon};
use crate::l10n::{common::T, Text};
use crate::motion;
use crate::theme::{self, semibold, ACCENT, ACCENT_SOFT, CHROME_EDGE, TEXT_DIM, TEXT_STRONG};
use egui::{pos2, vec2, Align, Align2, Id, Layout, Popup, Rect, Sense, Stroke, StrokeKind, UiBuilder, Vec2};

const BUTTON: Vec2 = Vec2::splat(36.);

impl Ui {
    pub(super) fn home_options(&mut self, ui: &mut egui::Ui, rect: Rect, inp: &UiInput, actions: &mut Vec<UiAction>) {
        let dock = Rect::from_min_size(rect.right_top() + vec2(-102., 10.), vec2(86., 40.));
        ui.scope_builder(UiBuilder::new().max_rect(dock).layout(Layout::right_to_left(Align::Center)), |ui| {
            self.overflow(ui, inp, false, actions);
            theme_button(ui, actions);
        });
    }

    pub(super) fn header_bar(&mut self, ui: &mut egui::Ui, inp: &UiInput, has_doc: bool, actions: &mut Vec<UiAction>) {
        let bar = ui.max_rect();
        let width = bar.width();
        let left = ui
            .scope_builder(UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 3.;
                let (r, file) = ui.allocate_exact_size(vec2(if width > 490. { 58. } else { 42. }, 42.), Sense::click());
                file.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::MenuFile.get()));
                let f = motion::feedback(ui, &file, r, false);
                motion::brand_mark(ui, Rect::from_center_size(r.left_center() + vec2(21., 0.), Vec2::splat(33. * f.scale)));
                if width > 490. {
                    icons::paint(
                        ui.painter(),
                        Rect::from_center_size(r.right_center() - vec2(12., 0.), Vec2::splat(14.)),
                        Icon::Caret,
                        *TEXT_DIM,
                    );
                }
                let file = file.on_hover_text(T::MenuFile.get()).on_hover_cursor(egui::CursorIcon::PointingHand);
                let id = Id::unique("file-actions");
                super::scroll_menu(Popup::menu(&file).id(id), |ui| self.file_menu(ui, inp, has_doc, actions));
                if take_keep_menu_open(ui.ctx()) {
                    Popup::open_id(ui.ctx(), id);
                }
                if !has_doc {
                    return;
                }
                if width >= 475. {
                    motion::v_divider(ui, 19., 6.);
                    if motion::icon_btn(ui, Icon::Open, BUTTON, false, T::TipOpen.get()).clicked() {
                        actions.push(UiAction::OpenDialog);
                    }
                }
                if width >= 395. {
                    crate::editui::save_button(ui, inp.edit, true, actions, |ui, tip| {
                        motion::icon_btn_badge(ui, Icon::Save, BUTTON, false, inp.edit.dirty, tip)
                    });
                }
                if width >= 730. && (self.ribbon_tab != RibbonTab::Read || inp.edit.can_undo || inp.edit.can_redo) {
                    motion::v_divider(ui, 19., 6.);
                    for (active, icon, tip, action) in [
                        (inp.edit.can_undo, Icon::Undo, crate::edit::text::T::TipUndo, EditAction::Undo),
                        (inp.edit.can_redo, Icon::Redo, crate::edit::text::T::TipRedo, EditAction::Redo),
                    ] {
                        ui.add_enabled_ui(active, |ui| {
                            if motion::icon_btn(ui, icon, BUTTON, false, tip.get()).clicked() {
                                actions.push(UiAction::Edit(action));
                            }
                        });
                    }
                }
            })
            .response
            .rect;
        let right = ui
            .scope_builder(UiBuilder::new().max_rect(bar).layout(Layout::right_to_left(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 5.;
                self.overflow(ui, inp, has_doc, actions);
                if !has_doc {
                    return;
                }
                if width >= 604. {
                    export_button(ui, actions);
                    motion::v_divider(ui, 19., 4.);
                }
                if width >= 745. && motion::icon_btn(ui, Icon::Print, BUTTON, false, T::TipPrint.get()).clicked() {
                    actions.push(UiAction::Print);
                }
                if motion::icon_btn(ui, Icon::Search, BUTTON, self.search_open, T::TipFind.get()).clicked() {
                    if self.search_open {
                        self.close_search();
                        actions.push(UiAction::SearchClosed);
                    } else {
                        self.open_search();
                        actions.push(UiAction::Search(self.search_text.clone()));
                    }
                }
                if width >= 880. && motion::icon_btn(ui, Icon::Command, BUTTON, false, T::TipPalette.get()).clicked() {
                    actions.push(UiAction::OpenPalette);
                }
            })
            .response
            .rect;
        if let DocStatus::Ready { name } = inp.status {
            let avail = right.left() - left.right() - 24.;
            if avail < 55. {
                return;
            }
            let mut job = egui::text::LayoutJob::simple_singleline(name.clone(), semibold(15.), *TEXT_STRONG);
            job.wrap = egui::text::TextWrapping::truncate_at_width((avail - 32.).min(520.));
            let g = ui.painter().layout_job(job);
            let w = (g.size().x + 32.).min(avail);
            let x = (bar.center().x - w * 0.5).clamp(left.right() + 8., right.left() - w - 6.);
            let r = Rect::from_min_size(pos2(x, bar.center().y - 19.), vec2(w, 38.));
            let resp = ui.interact(r, Id::unique("doc-title"), Sense::click());
            motion::feedback(ui, &resp, r, false);
            ui.painter().galley(r.center() - g.size() * 0.5, g, *TEXT_STRONG);
            if inp.edit.dirty {
                ui.painter().circle_filled(r.left_center() + vec2(7., 0.), 3., *ACCENT);
            }
            let tip = inp.doc.map_or_else(|| name.clone(), |d| format!("{}\n{}", d.path.display(), T::TipDocProps.get()));
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
            if resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.open_properties();
            }
        }
    }

    fn overflow(&mut self, ui: &mut egui::Ui, inp: &UiInput, has_doc: bool, actions: &mut Vec<UiAction>) {
        // Overflow / full application menu (`--menu main`, `--menu main-view`, F10, Alt).
        let menu_r = motion::icon_btn(ui, Icon::More, Vec2::splat(32.0), false, T::TipMenu.get());
        let menu_popup_id = Id::unique("velor-main-menu-popup");
        if !matches!(inp.status, DocStatus::Loading { .. }) {
            if let Some(which @ ("main" | "main-view")) = self.open_menu {
                self.open_menu = None;
                Popup::open_id(ui.ctx(), menu_popup_id);
                if which == "main-view" {
                    request_menu_section(ui.ctx(), T::MenuView.get());
                }
            }
        }
        show_menu(Popup::menu(&menu_r).id(menu_popup_id).align(egui::RectAlign::BOTTOM_END), |ui| {
            let max_h = (ui.ctx().content_rect().height() - 84.0).max(100.0);
            egui::ScrollArea::vertical()
                .id_salt("main-menu")
                .max_height(max_h)
                .min_scrolled_height(max_h)
                .show(ui, |ui| self.main_menu(ui, inp, has_doc, actions));
        });
        if take_keep_menu_open(ui.ctx()) {
            Popup::open_id(ui.ctx(), menu_popup_id);
        }
    }

    fn choose_mode(&mut self, tab: RibbonTab, edit: UiState, actions: &mut Vec<UiAction>) {
        if self.ribbon_tab == tab && tab != RibbonTab::Read {
            self.ribbon_open = !self.ribbon_open;
            return;
        }
        // Leaving Annotate puts down the active drawing tool. Otherwise the
        // next frame would put the user straight back into Annotate.
        let wants_strip = tab == RibbonTab::Annotate && edit.available && edit.annotate_denied.is_none();
        if edit.strip != wants_strip {
            actions.push(UiAction::Edit(EditAction::ToggleStrip));
        } else if tab == RibbonTab::Read && edit.form_design {
            actions.push(UiAction::Edit(EditAction::Form(crate::forms::FormCmd::ToggleDesign)));
        }
        self.ribbon_tab = tab;
        self.ribbon_open = tab != RibbonTab::Read;
    }

    pub(super) fn workspaces(&mut self, ui: &mut egui::Ui, inp: &UiInput, actions: &mut Vec<UiAction>) {
        let full = ui.available_rect_before_wrap();
        let height = mode_height(full.width(), full.height());
        let labels = height > MODE_ICON;
        // Theme and Settings stay at the foot. In a very short window only
        // the modes above them scroll.
        let foot = Rect::from_min_max(pos2(full.left(), full.bottom() - RAIL_FOOT + FOOT_GAP), full.max);
        let mut feet = ui.new_child(UiBuilder::new().max_rect(foot).layout(Layout::top_down(Align::Center)));
        feet.spacing_mut().item_spacing.y = MODE_GAP;
        theme_button(&mut feet, actions);
        if motion::icon_btn(&mut feet, Icon::Settings, BUTTON, self.settings.open, T::MenuSettings.get()).clicked() {
            self.settings.toggle();
        }
        let modes = Rect::from_min_max(full.min, pos2(full.right(), foot.top() - FOOT_GAP));
        let mut top = ui.new_child(UiBuilder::new().max_rect(modes).layout(Layout::top_down(Align::Center)));
        ui.advance_cursor_after_rect(full);
        egui::ScrollArea::vertical().id_salt("modes").auto_shrink(false).show(&mut top, |ui| {
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.y = MODE_GAP;
                let w = ui.available_width();
                if motion::icon_btn(ui, Icon::Sidebar, Vec2::splat(40.), self.sidebar, T::TipThumbnails.get()).clicked() {
                    self.toggle_sidebar();
                }
                let (rule, _) = ui.allocate_exact_size(vec2(31., 18.), Sense::hover());
                ui.painter().hline(rule.x_range(), rule.center().y, Stroke::new(1., *CHROME_EDGE));
                let top = ui.next_widget_position().y;
                let active = RibbonTab::ALL.iter().position(|m| *m == self.ribbon_tab).unwrap_or_default();
                let offset = motion::anim_f32(ui, Id::unique("mode-position"), active as f32, 0.245);
                let anchor = pos2(rule.center().x, top + offset * (height + MODE_GAP) + height * 0.5);
                let active_rect = Rect::from_center_size(anchor, vec2(w, height - 1.));
                ui.painter().rect_filled(active_rect, 14, *ACCENT_SOFT);
                if theme::is_high_contrast() {
                    ui.painter().rect_stroke(active_rect, 14, Stroke::new(1., *ACCENT), StrokeKind::Inside);
                }
                for tab in RibbonTab::ALL {
                    let selected = self.ribbon_tab == tab;
                    let (r, resp) = ui.allocate_exact_size(vec2(w, height), Sense::click());
                    let hover = motion::hover_t(ui, resp.id, resp.hovered() || resp.has_focus());
                    let sel = motion::toggle_t(ui, resp.id, selected);
                    let down = motion::press(ui, &resp);
                    let p = ui.painter();
                    p.rect_filled(r.shrink(down * 2.), 13, theme::HOVER.gamma_multiply(hover * (1. - sel)));
                    let ink = motion::mix(motion::mix(TEXT_DIM, TEXT_STRONG, hover), ACCENT, sel);
                    let c = r.center() - vec2(0., if labels { 9.5 + hover * 2. } else { 0. });
                    icons::paint(p, Rect::from_center_size(c, Vec2::splat(22.5 + sel + hover - down * 4.)), tab.icon(), ink);
                    if labels {
                        p.text(r.center() + vec2(0., 13.5), Align2::CENTER_CENTER, tab.label(), semibold(12.), ink);
                    }
                    if resp.has_focus() {
                        p.rect_stroke(r.shrink(1.), 13, Stroke::new(1.5, *ACCENT), StrokeKind::Inside);
                    }
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, tab.label()));
                    if selected && tab == RibbonTab::Read {
                        let id = Id::unique("reading-options");
                        super::scroll_menu(Popup::menu(&resp).id(id).align(egui::RectAlign::RIGHT_START), |ui| read_menu(ui, inp, actions));
                        if take_keep_menu_open(ui.ctx()) {
                            Popup::open_id(ui.ctx(), id);
                        }
                    }
                    let tip = if selected {
                        match tab {
                            RibbonTab::Read => T::ViewTools.get(),
                            _ if self.ribbon_open => T::TipCollapseRibbon.get(),
                            _ => T::TipExpandRibbon.get(),
                        }
                    } else {
                        tab.label()
                    };
                    if resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.choose_mode(tab, inp.edit, actions);
                    }
                }
            });
        });
    }
}

/// The panel button and the rule under it, each followed by a gap.
const RAIL_HEAD: f32 = 40. + MODE_GAP + 18. + MODE_GAP;
/// Theme and Settings, and the gap that separates them from the modes.
const RAIL_FOOT: f32 = FOOT_GAP + BUTTON.y + MODE_GAP + BUTTON.y;
const FOOT_GAP: f32 = 12.;
const MODE_GAP: f32 = 4.;
const MODE_LABELLED: f32 = 65.;
const MODE_ICON: f32 = 44.;
/// Icon buttons shrink to this before the modes start to scroll.
const MODE_MIN: f32 = 36.;

/// Height of one mode button. The labelled ones are taller, so they are
/// used only when all modes fit between the head and the foot.
fn mode_height(width: f32, height: f32) -> f32 {
    let n = RibbonTab::ALL.len() as f32;
    let room = height - RAIL_HEAD - RAIL_FOOT;
    if width > 65. && room >= n * (MODE_LABELLED + MODE_GAP) {
        MODE_LABELLED
    } else {
        ((room - (n - 1.) * MODE_GAP) / n).floor().clamp(MODE_MIN, MODE_ICON)
    }
}
impl RibbonTab {
    fn icon(self) -> Icon {
        match self {
            Self::Read => Icon::BookOpen,
            Self::Annotate => Icon::Pen,
            Self::Edit => Icon::EditText,
            Self::Page => Icon::Organize,
            Self::Tools => Icon::Layers,
        }
    }
}

pub(super) fn theme_button(ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
    use crate::theme::ThemeMode;
    let (icon, tip, next) =
        if theme::is_light() { (Icon::Moon, T::TipSwitchDark, ThemeMode::Dark) } else { (Icon::Sun, T::TipSwitchLight, ThemeMode::Light) };
    if motion::icon_btn(ui, icon, BUTTON, false, tip.get()).clicked() {
        actions.push(UiAction::Settings(crate::settings::Change::Theme(next)));
    }
}

fn read_menu(ui: &mut egui::Ui, inp: &UiInput, actions: &mut Vec<UiAction>) {
    ui.set_min_width(258.0);
    crate::readmode::menu(ui, crate::settings::get().reading, actions);
    crate::app::reflow_ui::menu_item(ui, true);
    for (label, shortcut, start) in [(crate::a11y::T::ReadAloud, "Ctrl+Shift+B", true), (crate::a11y::T::StopReading, "Ctrl+Shift+E", false)] {
        if menu_item(ui, label.get(), shortcut, false) {
            actions.push(UiAction::ReadAloud(start));
        }
    }
    ui.separator();
    if menu_item(ui, T::MenuRotateCw.get(), "Ctrl+R", false) {
        actions.push(UiAction::Rotate(true));
    }
    if menu_item(ui, T::MenuRotateCcw.get(), "Ctrl+Shift+R", false) {
        actions.push(UiAction::Rotate(false));
    }
    super::submenu(ui, T::MenuView.get(), |ui| {
        ui.set_min_width(240.0);
        crate::workflow::view_menu_items(ui, true, 0, actions);
        if menu_item(ui, T::MenuHud.get(), "F12", inp.hud_on) {
            actions.push(UiAction::ToggleHud);
        }
    });
    ui.separator();
    if menu_item(ui, crate::present::T::MenuPresent.get(), crate::present::SHORTCUT_PRESENT, false) {
        actions.push(UiAction::Workflow(crate::workflow::Action::Present));
    }
    if menu_item(ui, T::MenuFullScreen.get(), "F11", false) {
        actions.push(UiAction::ToggleFullscreen);
    }
}

fn export_button(ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
    let exp_r = motion::ribbon_btn(ui, Icon::Export, T::RibbonExport.get(), false, true, crate::create_export::text::T::MenuExport.get());
    super::scroll_menu(Popup::menu(&exp_r), |ui| {
        use crate::create_export::{text::T as ET, Export};
        use crate::pagetools::Tool;
        ui.set_min_width(250.0);
        let groups: [&[(Export, ET)]; 3] = [
            &[
                (Export::Docx, ET::ExportDocx),
                (Export::Text, ET::ExportText),
                (Export::Markdown, ET::ExportMarkdown),
                (Export::Html, ET::ExportHtml),
                (Export::Csv, ET::ExportCsv),
            ],
            &[(Export::Pages, ET::ExportPages), (Export::Svg, ET::ExportSvg), (Export::Images, ET::ExportImages)],
            &[(Export::Outline, ET::ExportOutline)],
        ];
        for (g, items) in groups.iter().enumerate() {
            if g > 0 {
                ui.separator();
            }
            for &(k, l) in *items {
                if menu_item(ui, l.get(), "", false) {
                    actions.push(UiAction::PageTool(Tool::Export(k)));
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_mode_releases_the_active_annotation_tool() {
        let mut ui = Ui::new();
        let mut actions = Vec::new();
        let mut edit = UiState { available: true, ..Default::default() };
        assert!(!ui.ribbon_open);
        ui.choose_mode(RibbonTab::Annotate, edit, &mut actions);
        assert!(ui.ribbon_open);
        assert_eq!(actions, [UiAction::Edit(EditAction::ToggleStrip)]);
        actions.clear();
        edit.strip = true;
        edit.tool = crate::edit::Tool::Highlight;
        ui.choose_mode(RibbonTab::Annotate, edit, &mut actions);
        assert!(!ui.ribbon_open && actions.is_empty(), "collapsing keeps the selected tool");
        ui.choose_mode(RibbonTab::Read, edit, &mut actions);
        assert!(!ui.ribbon_open);
        assert_eq!(actions, [UiAction::Edit(EditAction::ToggleStrip)]);
    }

    /// In a short window (a 1366 x 768 laptop at 125 %, or a larger
    /// interface size) Settings and the theme button stay on screen and
    /// work, the modes never run under them, and the modes drop their
    /// labels before they would have to scroll.
    #[test]
    fn rail_keeps_settings_reachable_in_short_windows() {
        use crate::l10n::Lang;
        use egui::accesskit::Role;
        use pdfrust_core::kurbo::Size;
        use std::sync::Arc;
        let named = |n: &egui::accesskit::Node, t: T| n.label().is_some_and(|l| [Lang::En, Lang::Hr].iter().any(|&lang| l == t.get_in(lang)));
        let thumbs = crate::thumbs::Thumbs::new();
        let nav = crate::nav::Nav::new(Arc::new(|| {}));
        let signatures = crate::signatures::Signatures::new();
        let extras = crate::docextras::DocExtras::default();
        let status = DocStatus::Ready { name: "report.pdf".into() };
        let info = super::super::DocInfo { path: "C:/docs/report.pdf".into(), bytes: Some(12345) };
        for height in [400., 430., 445., 470., 500., 540., 576., 600., 900.] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            ctx.enable_accesskit();
            let mut vp = crate::viewport::Viewport::new(1.0);
            vp.set_layout(Some(Arc::new(pdfrust_core::DocLayout::vertical([Size::new(612.0, 792.0); 3], 8.0, 8.0))));
            vp.set_size(900.0, 500.0);
            let mut state = Ui::new();
            let mut frame = |events: Vec<egui::Event>| {
                let input = UiInput {
                    status: &status,
                    hud: None,
                    hud_on: false,
                    hovering_file: false,
                    panning: false,
                    now: 0.0,
                    recent: &[],
                    thumbs: &thumbs,
                    doc: Some(&info),
                    search: Default::default(),
                    search_error: None,
                    search_hits: &[],
                    hand: false,
                    info: Default::default(),
                    page_unit: None,
                    text_cursor: false,
                    has_selection: false,
                    rotation: 0,
                    page_mode: super::super::PageMode::Single,
                    nav: &nav,
                    signatures: &signatures,
                    prepress: Default::default(),
                    edit: Default::default(),
                    tabs: None,
                    layers: None,
                    paged: false,
                    extras: &extras,
                    comments: None,
                };
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1000., height));
                let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                let mut actions = Vec::new();
                let mut out = ctx.run_ui(raw, |ui| {
                    state.show(ui, &input, &mut vp, &mut actions);
                });
                out.textures_delta.clear();
                out.platform_output.accesskit_update.unwrap().nodes
            };
            let nodes = frame(Vec::new());
            let bounds = |n: &egui::accesskit::Node| {
                let b = n.bounds().unwrap();
                Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
            };
            let find = |t: T| nodes.iter().find(|(_, n)| n.role() == Role::Button && named(n, t)).map(|(_, n)| bounds(n));
            let settings = find(T::MenuSettings).unwrap_or_else(|| panic!("no Settings button at {height}"));
            let theme = find(T::TipSwitchLight).or_else(|| find(T::TipSwitchDark)).expect("theme button");
            for (what, r) in [("Settings", settings), ("theme", theme)] {
                assert!(r.top() >= 0. && r.bottom() <= height, "{what} {r:?} is outside a {height} px window");
            }
            let modes: Vec<Rect> = nodes.iter().filter(|(_, n)| n.role() == Role::Tab).map(|(_, n)| bounds(n)).collect();
            assert_eq!(modes.len(), RibbonTab::ALL.len());
            // Below about 430 px even the smallest icons have to scroll.
            if height >= 430. {
                let last = modes.iter().map(|r| r.bottom()).fold(0., f32::max);
                assert!(last <= theme.top(), "modes end at {last}, the theme button starts at {} ({height} px)", theme.top());
            }
            let sizes = if height >= 600. { MODE_LABELLED..=MODE_LABELLED } else { MODE_MIN..=MODE_ICON };
            assert!(modes.iter().all(|r| sizes.contains(&r.height().round())), "{height} px: {modes:?}");

            let p = settings.center();
            let press = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            frame(vec![egui::Event::PointerMoved(p), press(true)]);
            frame(vec![press(false)]);
            assert!(state.settings.open, "Settings did not open at {height} px");
        }
    }
}
