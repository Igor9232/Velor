//! The header: file, modes and the tools that are always at hand.
use super::{menu_item, request_menu_section, show_menu, take_keep_menu_open, DocStatus, RibbonTab, Ui, UiAction, UiInput};
use crate::edit::{EditAction, UiState};
use crate::icons::{self, Icon};
use crate::l10n::{common::T, Text};
use crate::motion;
use crate::theme::{self, semibold, ACCENT, BODY, TEXT, TEXT_DIM, TEXT_STRONG};
use egui::{pos2, vec2, Align, Align2, Color32, FontId, Id, Layout, Popup, Rect, Sense, Stroke, StrokeKind, UiBuilder, Vec2};

const BUTTON: Vec2 = Vec2::splat(34.);

impl Ui {
    pub(super) fn home_options(&mut self, ui: &mut egui::Ui, rect: Rect, inp: &UiInput, actions: &mut Vec<UiAction>) {
        let dock = Rect::from_min_size(rect.right_top() + vec2(-102., 10.), vec2(86., 40.));
        ui.scope_builder(UiBuilder::new().max_rect(dock).layout(Layout::right_to_left(Align::Center)), |ui| {
            self.overflow(ui, inp, false, actions);
            theme_button(ui, actions);
        });
    }

    /// One row: the file, what you are doing with it, and what is always at
    /// hand. The modes keep their names for as long as there is room.
    pub(super) fn header_bar(&mut self, ui: &mut egui::Ui, inp: &UiInput, has_doc: bool, actions: &mut Vec<UiAction>) {
        let bar = ui.max_rect();
        let width = bar.width();
        let left = ui
            .scope_builder(UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 2.;
                self.file_button(ui, inp, width >= 820., has_doc, actions);
                if has_doc && motion::icon_btn(ui, Icon::Sidebar, BUTTON, self.sidebar, T::TipThumbnails.get()).clicked() {
                    self.toggle_sidebar();
                }
            })
            .response
            .rect;
        if !has_doc {
            ui.scope_builder(UiBuilder::new().max_rect(bar).layout(Layout::right_to_left(Align::Center)), |ui| {
                self.overflow(ui, inp, has_doc, actions);
            });
            return;
        }

        // The modes come next, also in the order of the Tab key. What stays
        // at the right is measured first to know the room they have.
        let show = Tools::fitting(width, self.ribbon_tab != RibbonTab::Read || inp.edit.can_undo || inp.edit.can_redo);
        let names = RibbonTab::ALL.map(|t| ui.painter().layout_no_wrap(t.label().into(), semibold(BODY), Color32::PLACEHOLDER));
        let text: f32 = names.iter().map(|g| g.size().x).sum();
        let room = bar.right() - left.right() - 14. - show.width();
        let look = match room {
            r if r >= text + 5. * MODE_FULL => ModeLook::Full,
            r if r >= text + 5. * MODE_TEXT => ModeLook::Text,
            _ => ModeLook::Icon((room / 5.).clamp(20., 40.)),
        };
        let widths: Vec<f32> = names.iter().map(|g| look.width(g.size().x)).collect();
        let strip = Rect::from_min_size(pos2(left.right() + 10., bar.center().y - 17.), vec2(widths.iter().sum(), 34.));
        self.modes(ui, strip, &widths, &names, look, inp, actions);

        let free = Rect::from_min_max(pos2(strip.right() + 4., bar.top()), bar.max);
        ui.scope_builder(UiBuilder::new().max_rect(free).layout(Layout::right_to_left(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            self.overflow(ui, inp, has_doc, actions);
            if show.settings && motion::icon_btn(ui, Icon::Settings, BUTTON, self.settings.open, T::MenuSettings.get()).clicked() {
                self.settings.toggle();
            }
            if show.theme {
                theme_button(ui, actions);
            }
            if show.export {
                motion::v_divider(ui, 16., 5.);
                export_button(ui, actions);
            }
            if show.print && motion::icon_btn(ui, Icon::Print, BUTTON, false, T::TipPrint.get()).clicked() {
                actions.push(UiAction::Print);
            }
            if show.save {
                crate::editui::save_button(ui, inp.edit, true, actions, |ui, tip| {
                    motion::icon_btn_badge(ui, Icon::Save, BUTTON, false, inp.edit.dirty, tip)
                });
            }
            if show.undo {
                for (active, icon, tip, action) in [
                    (inp.edit.can_redo, Icon::Redo, crate::edit::text::T::TipRedo, EditAction::Redo),
                    (inp.edit.can_undo, Icon::Undo, crate::edit::text::T::TipUndo, EditAction::Undo),
                ] {
                    ui.add_enabled_ui(active, |ui| {
                        if motion::icon_btn(ui, icon, BUTTON, false, tip.get()).clicked() {
                            actions.push(UiAction::Edit(action));
                        }
                    });
                }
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
            let rest = ui.available_width() - 20.;
            if rest >= 170. {
                ui.add_space(6.);
                palette_field(ui, rest.min(250.), actions);
            }
        });
    }

    fn file_button(&mut self, ui: &mut egui::Ui, inp: &UiInput, named: bool, has_doc: bool, actions: &mut Vec<UiAction>) {
        let name = ui.painter().layout_no_wrap(T::MenuFile.get().into(), semibold(BODY), Color32::PLACEHOLDER);
        let (r, file) = ui.allocate_exact_size(vec2(if named { 62. + name.size().x } else { 40. }, 36.), Sense::click());
        file.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::MenuFile.get()));
        let f = motion::feedback(ui, &file, r, false);
        motion::brand_mark(ui, Rect::from_center_size(r.left_center() + vec2(20., 0.), Vec2::splat(26. * f.scale)));
        if named {
            let h = name.size().y;
            ui.painter().galley(r.left_center() + vec2(41., -h * 0.5), name, f.ink);
            let caret = r.right_center() + vec2(-12., 1.2 * f.warmth);
            icons::paint(ui.painter(), Rect::from_center_size(caret, Vec2::splat(11.)), Icon::Caret, *TEXT_DIM);
        }
        let file = file.on_hover_text(T::MenuFile.get()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let id = Id::unique("file-actions");
        super::scroll_menu(Popup::menu(&file).id(id), |ui| self.file_menu(ui, inp, has_doc, actions));
        if take_keep_menu_open(ui.ctx()) {
            Popup::open_id(ui.ctx(), id);
        }
    }

    /// The modes in one row. The plate under the current one slides to the
    /// next and takes its width on the way.
    #[allow(clippy::too_many_arguments)]
    fn modes(
        &mut self,
        ui: &mut egui::Ui,
        strip: Rect,
        widths: &[f32],
        names: &[std::sync::Arc<egui::Galley>],
        look: ModeLook,
        inp: &UiInput,
        actions: &mut Vec<UiAction>,
    ) {
        let mut left = strip.left();
        let slots: Vec<Rect> = widths
            .iter()
            .map(|&w| {
                let r = Rect::from_min_size(pos2(left, strip.top()), vec2(w, strip.height()));
                left += w;
                r
            })
            .collect();
        let active = RibbonTab::ALL.iter().position(|m| *m == self.ribbon_tab).unwrap_or_default();
        let x = motion::anim_f32(ui, Id::unique("mode-x"), slots[active].left() - strip.left(), motion::PANEL_S);
        let w = motion::anim_f32(ui, Id::unique("mode-w"), slots[active].width(), motion::PANEL_S);
        let plate = Rect::from_min_size(pos2(strip.left() + x, strip.top()), vec2(w, strip.height()));
        motion::raised(ui.painter(), plate.shrink2(vec2(1., 1.)), theme::RADIUS);
        for (i, tab) in RibbonTab::ALL.into_iter().enumerate() {
            let selected = i == active;
            let r = slots[i];
            let resp = ui.interact(r, Id::unique(("mode", i)), Sense::click());
            let hover = motion::hover_t(ui, resp.id, resp.hovered() || resp.has_focus());
            let sel = motion::toggle_t(ui, resp.id, selected);
            let down = motion::press(ui, &resp);
            let p = ui.painter();
            p.rect_filled(r.shrink(1. + down), theme::RADIUS, theme::HOVER.gamma_multiply(hover * (1. - sel)));
            let ink = motion::mix(motion::mix(TEXT_DIM, TEXT, hover), TEXT_STRONG, sel);
            let icon = motion::mix(ink, ACCENT, sel);
            let (icon_x, text_x) = match look {
                ModeLook::Full => (Some(r.left() + 21.), Some(r.left() + 36.)),
                ModeLook::Text => (None, Some(r.left() + MODE_TEXT * 0.5)),
                ModeLook::Icon(_) => (Some(r.center().x), None),
            };
            if let Some(x) = icon_x {
                icons::paint(p, Rect::from_center_size(pos2(x, r.center().y), Vec2::splat(17. - down)), tab.icon(), icon);
            }
            if let Some(x) = text_x {
                p.galley(pos2(x, r.center().y - names[i].size().y * 0.5), names[i].clone(), ink);
            }
            if resp.has_focus() {
                p.rect_stroke(r.shrink(1.), theme::RADIUS, Stroke::new(1.5, *ACCENT), StrokeKind::Inside);
            }
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, tab.label()));
            let tip = match (selected, tab, self.ribbon_open) {
                (true, RibbonTab::Read, _) | (false, ..) => tab.label(),
                (true, _, true) => T::TipCollapseRibbon.get(),
                (true, _, false) => T::TipExpandRibbon.get(),
            };
            let quiet = tip == tab.label() && !matches!(look, ModeLook::Icon(_));
            let resp = if quiet { resp } else { resp.on_hover_text(tip) };
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.choose_mode(tab, inp.edit, actions);
            }
        }
    }

    fn overflow(&mut self, ui: &mut egui::Ui, inp: &UiInput, has_doc: bool, actions: &mut Vec<UiAction>) {
        // Overflow / full application menu (`--menu main`, `--menu main-view`, F10, Alt).
        let menu_r = motion::icon_btn(ui, Icon::More, BUTTON, false, T::TipMenu.get());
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
}

/// Around the name of a mode: with its icon, and without.
const MODE_FULL: f32 = 50.;
const MODE_TEXT: f32 = 24.;

#[derive(Clone, Copy)]
enum ModeLook {
    Full,
    Text,
    /// Icons alone, this wide each.
    Icon(f32),
}

impl ModeLook {
    fn width(self, text: f32) -> f32 {
        match self {
            Self::Full => text + MODE_FULL,
            Self::Text => text + MODE_TEXT,
            Self::Icon(w) => w,
        }
    }
}

/// The buttons at the right of the header that a window of this width has
/// room for. The rest are in the menu beside them, which is always there.
struct Tools {
    settings: bool,
    theme: bool,
    export: bool,
    print: bool,
    save: bool,
    undo: bool,
}

impl Tools {
    fn fitting(width: f32, editing: bool) -> Self {
        Self {
            settings: width >= 620.,
            theme: width >= 940.,
            export: width >= 880.,
            print: width >= 700.,
            save: width >= 400.,
            undo: editing && width >= 780.,
        }
    }

    /// Room to keep for them (menu and Find included).
    fn width(&self) -> f32 {
        let one = BUTTON.x + 2.;
        let buttons = 2 + self.settings as u8 + self.theme as u8 + self.print as u8 + self.save as u8 + 2 * self.undo as u8;
        f32::from(buttons) * one + if self.export { 128. } else { 0. }
    }
}

/// Every command by name: a field, since that is how it is used.
fn palette_field(ui: &mut egui::Ui, width: f32, actions: &mut Vec<UiAction>) {
    let (r, resp) = ui.allocate_exact_size(vec2(width, 32.), Sense::click());
    let h = motion::hover_t(ui, resp.id, resp.hovered() || resp.has_focus());
    let p = ui.painter();
    let edge = if resp.has_focus() || theme::is_high_contrast() { *ACCENT } else { Color32::TRANSPARENT };
    p.rect(r, theme::RADIUS, motion::mix(theme::HOVER, theme::PRESSED, h * 0.6), Stroke::new(1., edge), StrokeKind::Inside);
    let ink = motion::mix(TEXT_DIM, TEXT, h);
    p.text(r.left_center() + vec2(12., 0.), Align2::LEFT_CENTER, T::PaletteChip.get(), FontId::proportional(BODY), ink);
    p.text(r.right_center() - vec2(12., 0.), Align2::RIGHT_CENTER, "Ctrl+K", FontId::proportional(theme::CAPTION), *TEXT_DIM);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, T::TipPalette.get()));
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        actions.push(UiAction::OpenPalette);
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

pub(super) fn read_menu(ui: &mut egui::Ui, inp: &UiInput, actions: &mut Vec<UiAction>) {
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

    /// At any window width (a large interface size makes it narrow too)
    /// every mode is on screen, none runs under a neighbour, and Settings
    /// can be reached.
    #[test]
    fn modes_and_settings_stay_reachable_at_every_width() {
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
        for (width, lang) in [280., 400., 560., 640., 700., 780., 880., 940., 1100., 1280., 1920.].into_iter().flat_map(|w| [(w, Lang::En), (w, Lang::Hr)]) {
            crate::l10n::set_lang(lang);
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            ctx.enable_accesskit();
            let mut vp = crate::viewport::Viewport::new(1.0);
            vp.set_layout(Some(Arc::new(pdfrust_core::DocLayout::vertical([Size::new(612.0, 792.0); 3], 8.0, 8.0))));
            vp.set_size(900.0, 500.0);
            let mut state = Ui::new();
            let mut frame = |state: &mut super::super::Ui, events: Vec<egui::Event>| {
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
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 600.));
                let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                let mut actions = Vec::new();
                let mut out = ctx.run_ui(raw, |ui| {
                    state.show(ui, &input, &mut vp, &mut actions);
                });
                out.textures_delta.clear();
                out.platform_output.accesskit_update.unwrap().nodes
            };
            let nodes = frame(&mut state, Vec::new());
            let bounds = |n: &egui::accesskit::Node| {
                let b = n.bounds().unwrap();
                Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
            };
            let find = |t: T| nodes.iter().find(|(_, n)| n.role() == Role::Button && named(n, t)).map(|(_, n)| bounds(n));
            let mut row: Vec<Rect> = nodes.iter().filter(|(_, n)| n.role() == Role::Tab).map(|(_, n)| bounds(n)).collect();
            assert_eq!(row.len(), RibbonTab::ALL.len());
            for t in [T::MenuFile, T::TipThumbnails, T::TipFind, T::TipMenu] {
                row.push(find(t).unwrap_or_else(|| panic!("no {} at {width}", t.get())));
            }
            row.extend([T::TipPrint, T::TipPalette, T::MenuSettings, T::TipSwitchDark, T::TipSwitchLight].into_iter().filter_map(find));
            row.sort_by(|a, b| a.left().total_cmp(&b.left()));
            assert!(row[0].left() >= 0. && row.last().unwrap().right() <= width, "{width}: {row:?}");
            for pair in row.windows(2) {
                assert!(pair[0].right() <= pair[1].left() + 0.5, "{width} {lang:?}: {pair:?} overlap");
            }
            // Below this it is in the menu.
            let Some(settings) = find(T::MenuSettings) else {
                assert!(width < 640.);
                continue;
            };

            let p = settings.center();
            let press = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            frame(&mut state, vec![egui::Event::PointerMoved(p), press(true)]);
            frame(&mut state, vec![press(false)]);
            assert!(state.settings.open, "Settings did not open at {width} px");
            state.settings.toggle();

            // A mode brings its tools, and one more click puts them away.
            for open in [true, false] {
                let nodes = frame(&mut state, Vec::new());
                let edit = nodes.iter().find(|(_, n)| n.role() == Role::Tab && n.label() == Some(RibbonTab::Edit.label())).unwrap();
                let p = bounds(&edit.1).center();
                let press = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                frame(&mut state, vec![egui::Event::PointerMoved(p), press(true)]);
                frame(&mut state, vec![press(false)]);
                assert!(state.ribbon_tab == RibbonTab::Edit && state.ribbon_open == open, "{width} px, {open}");
            }
        }
    }
}
