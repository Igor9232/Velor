//! The interface parts of `docextras.rs` that are not a panel of their
//! own: its dialogs and prompts, the tooltip of links that lead somewhere
//! other than an address, its menu items, and page labels where the
//! interface names pages.

use egui::{Align, CornerRadius, Frame, Id, Layout, Margin, RichText, Stroke, Vec2};

use crate::docextras::{Action, Dialog, DocExtras, Prompt, T};
use crate::l10n::Text;
use crate::theme::{ACCENT, ON_ACCENT, POPUP_BG, POPUP_EDGE, RADIUS, TEXT, TEXT_DIM};
use crate::ui::{UiAction, UiInput};

/// The label of page `page` as the interface shows it.
pub fn page_label(inp: &UiInput, page: usize) -> String {
    inp.extras.page_label(page)
}

/// "Page iv" where the interface says "Page 4".
pub fn page_name(inp: &UiInput, page: usize) -> String {
    crate::l10n::common::T::RecentPage.fill(&[&inp.extras.page_label(page)])
}

fn modal_frame(ctx: &egui::Context) -> Frame {
    Frame::new()
        .fill(*POPUP_BG)
        .stroke(Stroke::new(1.0, POPUP_EDGE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(22))
        .shadow(ctx.global_style().visuals.window_shadow)
}

fn title(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(crate::theme::SUBTITLE).color(TEXT)).selectable(false));
    ui.add_space(8.0);
}

/// The dialogs and prompts of these features.
pub fn show(ctx: &egui::Context, inp: &UiInput, out: &mut Vec<UiAction>) {
    let x = inp.extras;
    let mut actions = Vec::new();
    let label = |p: usize| x.page_label(p);
    if let Some(p) = &x.prompt {
        prompt(ctx, p, &mut actions);
    } else if let Some(d) = &x.dialog {
        let r = egui::Modal::new(Id::unique("pdfrust-extras-dialog")).frame(modal_frame(ctx)).show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            match d {
                Dialog::Destinations => {
                    title(ui, T::DestsTitle.get());
                    crate::destinations_panel::body(ui, x, &label, &mut actions);
                }
                Dialog::Text { title: t, text, note } => {
                    ui.set_width(620.0);
                    title(ui, t);
                    if let Some(n) = note {
                        ui.add(egui::Label::new(RichText::new(n).size(crate::theme::CAPTION).color(TEXT_DIM)).wrap());
                    }
                    let max_h = (ui.ctx().content_rect().height() - 220.0).clamp(160.0, 560.0);
                    egui::ScrollArea::both().max_height(max_h).min_scrolled_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
                        // Read-only: a `&str` buffer cannot be edited, but can be selected and copied.
                        let mut view: &str = text.as_str();
                        ui.add(egui::TextEdit::multiline(&mut view).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).code_editor());
                    });
                    if ui.button(T::CopyText.get()).clicked() {
                        ui.ctx().copy_text(text.clone());
                    }
                }
            }
            ui.add_space(10.0);
            ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
                ui.button(T::Close.get()).clicked()
            })
            .inner
        });
        if r.inner || r.should_close() {
            actions.push(Action::CloseDialog);
        }
    }
    out.extend(actions.into_iter().map(UiAction::Extras));
}

fn prompt(ctx: &egui::Context, p: &Prompt, actions: &mut Vec<Action>) {
    let r = egui::Modal::new(Id::unique("pdfrust-extras-prompt")).frame(modal_frame(ctx)).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.spacing_mut().item_spacing.y = 6.0;
        let mut choice = None;
        match p {
            Prompt::Notice { title: t, body, detail } => {
                title(ui, t);
                ui.add(egui::Label::new(RichText::new(body).color(TEXT_DIM)).selectable(false).wrap());
                if let Some(d) = detail {
                    let shown: String = if d.chars().count() > 600 { d.chars().take(600).chain("…".chars()).collect() } else { d.clone() };
                    Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(CornerRadius::same(RADIUS)).inner_margin(Margin::same(8)).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(shown).monospace().size(crate::theme::CAPTION).color(TEXT)).wrap());
                    });
                }
                ui.add_space(12.0);
                ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(T::Close.get()).clicked() {
                        choice = Some(Action::DismissPrompt);
                    }
                });
            }
            Prompt::OpenFile { path, .. } => {
                title(ui, T::OpenFileTitle.get());
                ui.add(egui::Label::new(RichText::new(T::OpenFileQuestion.get()).color(TEXT_DIM)).selectable(false).wrap());
                ui.add(egui::Label::new(RichText::new(path.display().to_string()).color(ACCENT)).wrap());
                ui.add_space(12.0);
                ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 30.0), Layout::right_to_left(Align::Center), |ui| {
                    let open = egui::Button::new(RichText::new(T::Open.get()).color(ON_ACCENT)).fill(*ACCENT).stroke(Stroke::NONE);
                    if ui.add(open).clicked() {
                        choice = Some(Action::ConfirmPrompt);
                    }
                    if ui.button(T::Cancel.get()).clicked() {
                        choice = Some(Action::DismissPrompt);
                    }
                });
            }
        }
        choice
    });
    match r.inner {
        Some(a) => actions.push(a),
        None if r.should_close() => actions.push(Action::DismissPrompt),
        None => {}
    }
}

/// The tooltip of the link under the pointer when it does not lead to an
/// address (`nav::tooltip` shows those): the page, file or command.
pub fn link_tooltip(ctx: &egui::Context, inp: &UiInput) {
    let nav = inp.nav;
    let Some(h) = &nav.hover else { return };
    if nav.press.is_some() || nav.prompt.is_some() || crate::nav::link_tip(&h.link.target).is_some() {
        return;
    }
    let x = inp.extras;
    let label = |p: usize| x.page_label(p);
    let dir = x.path().and_then(|p| p.parent());
    let typed = x
        .link_infos(h.page as usize)
        .and_then(|infos| crate::link_actions::info_at(infos, &h.link.rect).map(|i| (i.actions.clone(), i.contents.clone())));
    let text = match (&typed, &h.link.target) {
        (Some((a, _)), _) => crate::link_actions::describe(a, dir, &label),
        (None, pdfrust_scene::Target::Dest(d)) => Some(T::TipGoToPage.fill(&[&label(d.page)])),
        _ => None,
    };
    let Some(mut text) = text else { return };
    if let Some(c) = typed.and_then(|t| t.1).filter(|c| !c.trim().is_empty()) {
        text = format!("{text}\n{}", c.trim());
    }
    egui::Area::new(Id::unique("pdfrust-link-tooltip-extra"))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .fixed_pos(h.at + Vec2::new(14.0, 20.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(*POPUP_BG)
                .stroke(Stroke::new(1.0, POPUP_EDGE))
                .corner_radius(CornerRadius::same(RADIUS))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_max_width(420.0);
                    let short: String = if text.chars().count() > 300 { text.chars().take(300).chain("…".chars()).collect() } else { text.clone() };
                    ui.add(egui::Label::new(RichText::new(short).size(crate::theme::LABEL).color(TEXT)).selectable(false).wrap());
                });
        });
}

/// Lines of the main menu: "Named destination…", "Copy page text in
/// reading order".
pub fn menu_items(ui: &mut egui::Ui, inp: &UiInput, has_doc: bool, out: &mut Vec<UiAction>) {
    ui.add_enabled_ui(has_doc, |ui| {
        if ui.add(egui::Button::new(T::MenuReadingOrder.get())).on_hover_text(T::MenuReadingOrderTip.get()).clicked() {
            out.push(UiAction::Extras(Action::CopyReadingOrder));
            ui.close();
        }
        if ui.add(egui::Button::new(T::MenuDestinations.get())).clicked() {
            out.push(UiAction::Extras(Action::OpenDestinations));
            ui.close();
        }
    });
    let _ = inp;
}

/// The extra tabs of the side panel the shown document has content for.
pub fn side_tabs(x: &DocExtras) -> (bool, bool) {
    (x.has_attachments(), x.is_tagged())
}
